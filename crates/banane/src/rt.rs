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
//! - The 128-bit integer conversions to and from `float` and `double`
//!   (`__floattidf` and the rest), which clang calls for `__int128` casts.
//!   Xcode links them from `libclang_rt.ios.a` too; see [`INT128_FP`].
//!
//! - For deployment targets before iOS 6, the program's entry point,
//!   `start` (`crt1.o` in Xcode's SDKs, which cerise doesn't ship): those
//!   systems start executables through `LC_UNIXTHREAD` rather than
//!   `LC_MAIN`. See [`startup`].
//! - For deployment targets before iOS 5, the ARC entry points
//!   (`objc_retain`, `objc_storeStrong`, ...), which libobjc gained in
//!   iOS 5; Xcode links `libarclite` for them. See [`arclite`].
//!
//! Each helper is its own archive member, so an app links only what it
//! references, as with Xcode. The archive is built once per target triple
//! into banane's home.

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Bumped when the sources change, so cached archives are rebuilt.
const VERSION: u32 = 4;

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

/// The entry point for executables that start through `LC_UNIXTHREAD`
/// (deployment targets before iOS 6). dyld jumps to `start` with the
/// stack pointer at argc, then argv, envp and the "apple" strings, each
/// list ending in NULL. It records them where libSystem finds them (the
/// `__program_vars` section dyld hands libSystem's initializer) and calls
/// exit(main(...)). 32-bit ARM only: every architecture that runs iOS 5 or
/// earlier.
const START_ASM: &str = r#"
	.text
	.align 2
	.globl start
	.code 32
start:
	ldr	r0, [sp]		@ argc
	add	r1, sp, #4		@ argv
	add	r2, r1, r0, lsl #2
	add	r2, r2, #4		@ envp, past argv's NULL
	mov	r3, r2
1:	ldr	r12, [r3], #4		@ apple, past envp's NULL
	cmp	r12, #0
	bne	1b
	bic	sp, sp, #7		@ the AAPCS wants an 8-byte aligned stack
	bl	_banane_start
2:	b	2b
"#;

const START_C: &str = r#"
struct banane_mach_header;
extern const struct banane_mach_header _mh_execute_header;
int NXArgc;
const char **NXArgv;
const char **environ;
const char *__progname;
struct banane_program_vars {
  const void *mh;
  int *argc;
  const char ***argv;
  const char ***envp;
  const char **progname;
};
__attribute__((used, section("__DATA,__program_vars")))
static struct banane_program_vars banane_vars = {
  &_mh_execute_header, &NXArgc, &NXArgv, &environ, &__progname,
};
extern int main(int, const char **, const char **, const char **);
extern void exit(int) __attribute__((noreturn));
__attribute__((noreturn, used))
void banane_start(int argc, const char **argv, const char **envp, const char **apple) {
  NXArgc = argc;
  NXArgv = argv;
  environ = envp;
  const char *name = argv[0] ? argv[0] : "";
  for (const char *p = name; *p; p++)
    if (*p == '/') __progname = p + 1;
  if (!__progname) __progname = name;
  exit(main(argc, argv, envp, apple));
}
"#;

/// ARC's entry points, for systems whose libobjc predates them (before
/// iOS 5), written with plain messages as manual retain/release code would
/// send them. `__weak` needs the runtime's help and clang refuses it for
/// these targets, so there is nothing for it here.
///
/// clang 18 also leaves undefined references to the `llvm.objc.*`
/// intrinsics' own names in objects built for these targets (nothing
/// calls them); defining those names keeps ld64 from failing on them.
const ARCLITE: &str = r#"
typedef struct banane_objc_object *id;
typedef struct banane_objc_selector *SEL;
extern id objc_msgSend(id, SEL, ...);
extern SEL sel_registerName(const char *);
extern id objc_getClass(const char *);
extern void *_Block_copy(const void *) __attribute__((weak_import));
#define SEND(o, name) ({ static SEL s; if (!s) s = sel_registerName(name); \
  ((id (*)(id, SEL))objc_msgSend)((o), s); })

id objc_retain(id o) { return o ? SEND(o, "retain") : o; }
void objc_release(id o) { if (o) SEND(o, "release"); }
id objc_autorelease(id o) { return o ? SEND(o, "autorelease") : o; }
id objc_retainAutorelease(id o) { return objc_autorelease(objc_retain(o)); }
id objc_autoreleaseReturnValue(id o) { return objc_autorelease(o); }
id objc_retainAutoreleaseReturnValue(id o) { return objc_autorelease(objc_retain(o)); }
id objc_retainAutoreleasedReturnValue(id o) { return objc_retain(o); }
id objc_claimAutoreleasedReturnValue(id o) { return objc_retain(o); }
id objc_unsafeClaimAutoreleasedReturnValue(id o) { return o; }
void objc_storeStrong(id *p, id o) {
  id old = *p;
  *p = objc_retain(o);
  objc_release(old);
}
id objc_retainBlock(id b) { return b ? (id)_Block_copy(b) : b; }
void *objc_autoreleasePoolPush(void) {
  return SEND(SEND(objc_getClass("NSAutoreleasePool"), "alloc"), "init");
}
void objc_autoreleasePoolPop(void *pool) { SEND((id)pool, "drain"); }

#define INTRINSIC(ret, name, params, args) \
  ret banane_llvm_##name params __asm("_llvm.objc." #name); \
  ret banane_llvm_##name params { return objc_##name args; }
INTRINSIC(id, retain, (id o), (o))
INTRINSIC(void, release, (id o), (o))
INTRINSIC(id, autorelease, (id o), (o))
INTRINSIC(id, retainAutorelease, (id o), (o))
INTRINSIC(id, autoreleaseReturnValue, (id o), (o))
INTRINSIC(id, retainAutoreleaseReturnValue, (id o), (o))
INTRINSIC(id, retainAutoreleasedReturnValue, (id o), (o))
INTRINSIC(id, claimAutoreleasedReturnValue, (id o), (o))
INTRINSIC(id, unsafeClaimAutoreleasedReturnValue, (id o), (o))
INTRINSIC(void, storeStrong, (id *p, id o), (p, o))
INTRINSIC(id, retainBlock, (id b), (b))
INTRINSIC(void *, autoreleasePoolPush, (void), ())
INTRINSIC(void, autoreleasePoolPop, (void *p), (p))
"#;

/// clang's 128-bit integer and floating-point conversions, written for
/// banane from their contract (correctly rounded to nearest-even; out of
/// range values saturate, NaN gives 0, as compiler-rt's do). Only 64-bit
/// targets have `__int128`, so the member is empty on 32-bit ARM.
pub(crate) const INT128_FP: &str = r#"
#ifdef __SIZEOF_INT128__
typedef unsigned __int128 u128;
typedef __int128 i128;
typedef unsigned long long u64;

static int bits_of(u128 a) {
  u64 hi = (u64)(a >> 64);
  return hi ? 128 - __builtin_clzll(hi) : 64 - __builtin_clzll((u64)a);
}
/* 2^e, for 0 <= e <= 64. */
static double pow2(int e) {
  union { u64 u; double d; } p = { (u64)(1023 + e) << 52 };
  return p.d;
}
/* a >= 2^64 as 64 bits and a shift, with the bits shifted out folded into
   the lowest bit so that one rounding of the result is still correct. */
static u64 squash(u128 a, int *shift) {
  int s = bits_of(a) - 64;
  u64 v = (u64)(a >> s);
  if (a & (((u128)1 << s) - 1)) v |= 1;
  *shift = s;
  return v;
}
double __floatuntidf(u128 a) {
  if (!(a >> 64)) return (double)(u64)a;
  int s;
  u64 v = squash(a, &s);
  return (double)v * pow2(s);
}
float __floatuntisf(u128 a) {
  if (!(a >> 64)) return (float)(u64)a;
  int s;
  u64 v = squash(a, &s);
  return (float)((float)v * pow2(s));
}
double __floattidf(i128 a) {
  return a < 0 ? -__floatuntidf(-(u128)a) : __floatuntidf((u128)a);
}
float __floattisf(i128 a) {
  return a < 0 ? -__floatuntisf(-(u128)a) : __floatuntisf((u128)a);
}
/* |x|'s integer part, saturating at 2^128 - 1; *neg says x < 0. */
static u128 trunc_u(u64 bits, int mbits, int bias, int ebits, int *neg) {
  *neg = (int)(bits >> (mbits + ebits));
  int e = (int)((bits >> mbits) & ((1u << ebits) - 1));
  u64 frac = bits & (((u64)1 << mbits) - 1);
  if (e == (1 << ebits) - 1) return frac ? 0 : ~(u128)0; /* NaN, inf */
  e -= bias;
  if (e < 0) return 0;
  if (e >= 128) return ~(u128)0;
  u128 m = (u128)(frac | ((u64)1 << mbits));
  return e < mbits ? m >> (mbits - e) : m << (e - mbits);
}
static u64 dbits(double x) { union { double d; u64 u; } v = { x }; return v.u; }
static u64 fbits(float x) { union { float f; unsigned u; } v = { x }; return v.u; }
static u128 fix_u(u128 m, int neg) { return neg ? 0 : m; }
static i128 fix_i(u128 m, int neg) {
  u128 lim = (u128)1 << 127;
  if (neg) return m >= lim ? (i128)lim : -(i128)m; /* INT128_MIN saturates */
  return m >= lim ? (i128)(lim - 1) : (i128)m;
}
u128 __fixunsdfti(double x) { int n; u128 m = trunc_u(dbits(x), 52, 1023, 11, &n); return fix_u(m, n); }
u128 __fixunssfti(float x) { int n; u128 m = trunc_u(fbits(x), 23, 127, 8, &n); return fix_u(m, n); }
i128 __fixdfti(double x) { int n; u128 m = trunc_u(dbits(x), 52, 1023, 11, &n); return fix_i(m, n); }
i128 __fixsfti(float x) { int n; u128 m = trunc_u(fbits(x), 23, 127, 8, &n); return fix_i(m, n); }
#endif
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
    let mut sources = vec![
        ("version_check.c".to_string(), VERSION_CHECK.to_string()),
        ("int128_fp.c".to_string(), INT128_FP.to_string()),
    ];
    for lib in SWIFT_COMPAT {
        sources.push((
            format!("{lib}.c"),
            format!("char banane_{lib} __asm(\"__swift_FORCE_LOAD_$_{lib}\") = 0;\n"),
        ));
    }
    build(clang, target, sdk, "libbanane_rt.a", &sources)
}

/// An archive with the entry point `start`, for executables whose
/// deployment target predates iOS 6 (see [`START_ASM`]). Link it with
/// `-force_load` and clang's `-nostartfiles`.
pub fn startup(clang: &Path, target: &str, sdk: &str) -> Result<PathBuf> {
    build(
        clang,
        target,
        sdk,
        "libbanane_start.a",
        &[
            ("start.s".into(), START_ASM.into()),
            ("start_main.c".into(), START_C.into()),
        ],
    )
}

/// An archive with ARC's entry points, for ARC code whose deployment
/// target predates iOS 5 (see [`ARCLITE`]). Link it with `-force_load`, as
/// Xcode links libarclite, so its definitions win over libobjc's.
pub fn arclite(clang: &Path, target: &str, sdk: &str) -> Result<PathBuf> {
    build(
        clang,
        target,
        sdk,
        "libbanane_arclite.a",
        &[("arclite.c".into(), ARCLITE.into())],
    )
}

/// Compiles `sources` (named with their extension, `.c` or `.s`) for
/// `target` into the archive `name` in banane's home, once per target.
fn build(
    clang: &Path,
    target: &str,
    sdk: &str,
    name: &str,
    sources: &[(String, String)],
) -> Result<PathBuf> {
    // Keyed on the whole triple: ld64 warns about objects built for a
    // later deployment target than the link's.
    let key = target;
    let dir = crate::env::home()
        .join("rt")
        .join(format!("v{VERSION}-{key}"));
    let out = dir.join(name);
    if out.is_file() {
        return Ok(out);
    }
    let ar = crate::env::llvm_tool("llvm-ar")
        .ok_or_else(|| anyhow!("llvm-ar was not found; install LLVM"))?;
    let work = dir.join(format!("work-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&work).with_context(|| format!("creating {}", work.display()))?;
    let mut objects = Vec::new();
    for (file, text) in sources {
        let src = work.join(file);
        let obj = src.with_extension("o");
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
                "compiling banane's runtime ({file}): {}",
                String::from_utf8_lossy(&o.stderr)
            );
        }
        objects.push(obj);
    }
    let tmp = work.join(name);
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
