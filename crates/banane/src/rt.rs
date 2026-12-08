//! banane's link-time runtime: the static helpers that Xcode's toolchain
//! links into apps and that a Linux or Windows LLVM and Swift toolchain
//! don't have for iOS.
//!
//! - `__isPlatformVersionAtLeast` and `__isOSVersionAtLeast`, which clang
//!   calls for `@available` / `#available` checks. Xcode links them from
//!   clang's `libclang_rt.ios.a`; they ask dyld through libSystem's
//!   `_availability_version_check`.
//! - The `__swift_FORCE_LOAD_$_swiftCompatibility*` symbols. Swift objects
//!   built for older deployment targets reference them so the linker pulls
//!   in Swift's back-deployment libraries (`libswiftCompatibility56.a` and
//!   so on, which ship only in Apple's toolchains). They patch the Swift
//!   runtime of OS versions older than any cerise targets, so here they
//!   are empty.
//!
//! Each helper is its own archive member, so an app links only what it
//! references, as with Xcode. The archive is built once per target triple
//! into banane's home.

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Bumped when the sources change, so cached archives are rebuilt.
const VERSION: u32 = 2;

const VERSION_CHECK: &str = r#"
#include <stdint.h>
typedef struct { uint32_t platform; uint32_t version; } banane_build_version;
/* libSystem has this from iOS 13; older systems (armv7's iOS 10) answer
   from SystemVersion.plist instead, as clang's own runtime does. */
extern _Bool _availability_version_check(uint32_t count, banane_build_version versions[])
    __attribute__((weak_import));
typedef struct __sFILE FILE;
extern FILE *fopen(const char *, const char *);
extern unsigned long fread(void *, unsigned long, unsigned long, FILE *);
extern int fclose(FILE *);
static uint32_t banane_os_version(void) {
  static uint32_t cached;
  if (cached) return cached;
  char buf[4096];
  unsigned long n = 0;
  FILE *f = fopen("/System/Library/CoreServices/SystemVersion.plist", "r");
  if (f) { n = fread(buf, 1, sizeof buf - 1, f); fclose(f); }
  buf[n] = 0;
  const char *key = "<key>ProductVersion</key>";
  char *p = buf;
  for (; *p; p++) {
    const char *k = key, *q = p;
    while (*k && *q == *k) { k++; q++; }
    if (!*k) { p = (char *)q; break; }
  }
  while (*p && (*p < '0' || *p > '9')) p++;
  uint32_t part[3] = {0, 0, 0};
  for (int i = 0; i < 3 && *p >= '0' && *p <= '9'; i++) {
    while (*p >= '0' && *p <= '9') part[i] = part[i] * 10 + (uint32_t)(*p++ - '0');
    if (*p == '.') p++; else break;
  }
  cached = (part[0] << 16) | ((part[1] & 0xff) << 8) | (part[2] & 0xff);
  return cached;
}
#ifdef BANANE_SIMULATOR
#define BANANE_PLATFORM 7 /* PLATFORM_IOSSIMULATOR */
#else
#define BANANE_PLATFORM 2 /* PLATFORM_IOS */
#endif
int32_t __isPlatformVersionAtLeast(uint32_t platform, uint32_t major, uint32_t minor,
                                   uint32_t subminor) {
  banane_build_version v = {platform, (major << 16) | ((minor & 0xff) << 8) | (subminor & 0xff)};
  if (!_availability_version_check) return banane_os_version() >= v.version;
  return _availability_version_check(1, &v);
}
int32_t __isOSVersionAtLeast(int32_t major, int32_t minor, int32_t subminor) {
  return __isPlatformVersionAtLeast(BANANE_PLATFORM, (uint32_t)major, (uint32_t)minor,
                                    (uint32_t)subminor);
}
"#;

/// Swift's back-deployment libraries, by the name their force-load symbol
/// carries.
const SWIFT_COMPAT: &[&str] = &[
    "swiftCompatibility50",
    "swiftCompatibility51",
    "swiftCompatibility56",
    "swiftCompatibilityConcurrency",
    "swiftCompatibilityDynamicReplacements",
    "swiftCompatibilityPacks",
    "swiftCompatibilitySpan",
];

/// The runtime archive for `target` (a clang target triple such as
/// `arm64-apple-ios27.0-simulator`), building it if needed.
pub fn archive(clang: &Path, target: &str, sdk: &str) -> Result<PathBuf> {
    // The deployment version doesn't change the code; key on the rest.
    let key: String = target
        .chars()
        .filter(|c| !c.is_ascii_digit() && *c != '.')
        .collect();
    let dir = crate::env::home()
        .join("rt")
        .join(format!("v{VERSION}-{key}"));
    let out = dir.join("libbanane_rt.a");
    if out.is_file() {
        return Ok(out);
    }
    let ar = crate::env::llvm_tool("llvm-ar")
        .ok_or_else(|| anyhow!("llvm-ar was not found; install LLVM"))?;
    let work = dir.join(format!("work-{}", std::process::id()));
    std::fs::create_dir_all(&work).with_context(|| format!("creating {}", work.display()))?;
    let mut sources = vec![("version_check".to_string(), VERSION_CHECK.to_string())];
    for lib in SWIFT_COMPAT {
        sources.push((
            lib.to_string(),
            format!("char banane_{lib} __asm(\"__swift_FORCE_LOAD_$_{lib}\") = 0;\n"),
        ));
    }
    let mut objects = Vec::new();
    for (name, text) in &sources {
        let src = work.join(format!("{name}.c"));
        let obj = work.join(format!("{name}.o"));
        std::fs::write(&src, text)?;
        let mut cmd = Command::new(clang);
        cmd.args(["-target", target, "-isysroot", sdk, "-O2", "-c"]);
        if target.ends_with("-simulator") {
            cmd.arg("-DBANANE_SIMULATOR");
        }
        let o = cmd
            .arg(&src)
            .arg("-o")
            .arg(&obj)
            .output()
            .with_context(|| format!("running {}", clang.display()))?;
        if !o.status.success() {
            bail!(
                "compiling banane's runtime ({name}): {}",
                String::from_utf8_lossy(&o.stderr)
            );
        }
        objects.push(obj);
    }
    let tmp = work.join("libbanane_rt.a");
    let o = Command::new(&ar)
        .args(["rcs", "--format=darwin"])
        .arg(&tmp)
        .args(&objects)
        .output()
        .with_context(|| format!("running {}", ar.display()))?;
    if !o.status.success() {
        bail!(
            "archiving banane's runtime: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }
    // Rename into place so concurrent builds never see half an archive.
    std::fs::rename(&tmp, &out)?;
    let _ = std::fs::remove_dir_all(&work);
    Ok(out)
}
