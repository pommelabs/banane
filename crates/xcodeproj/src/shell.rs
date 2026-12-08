//! Script phases on hosts whose /bin/sh is not bash.
//!
//! On macOS, /bin/sh is bash, and scripts rely on it (Flutter's
//! xcode_backend.sh uses `set -o pipefail`). Where /bin/sh is another shell,
//! such as dash on Debian and Ubuntu, script phases run with bash instead,
//! and so do `/bin/sh` commands in them, with either build engine.

use std::path::Path;

/// bash, when `shell` is `/bin/sh` and this system's /bin/sh is not bash.
pub fn bash_for_sh(shell: &str) -> Option<String> {
    if shell != "/bin/sh" || cfg!(windows) {
        return None;
    }
    let target = std::fs::canonicalize("/bin/sh").ok()?;
    if target.file_name().is_some_and(|n| n == "bash") {
        return None;
    }
    ["/bin/bash", "/usr/bin/bash"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .map(str::to_string)
}

/// Replaces `/bin/sh` where it is run as a command in `script` with `bash`.
pub fn sh_to_bash(script: &str, bash: &str) -> String {
    let mut out = String::with_capacity(script.len());
    let mut rest = script;
    while let Some(i) = rest.find("/bin/sh") {
        let before = rest[..i].chars().last().or_else(|| out.chars().last());
        let after = rest[i + 7..].chars().next();
        let starts = before.is_none_or(|c| c.is_whitespace() || ";&|(`\"'".contains(c));
        let ends = after.is_none_or(|c| c.is_whitespace() || ";&|)`\"'".contains(c));
        out.push_str(&rest[..i]);
        out.push_str(if starts && ends { bash } else { "/bin/sh" });
        rest = &rest[i + 7..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::sh_to_bash;

    #[test]
    fn replaces_sh_commands_only() {
        let b = "/usr/bin/bash";
        assert_eq!(
            sh_to_bash("/bin/sh \"$FLUTTER_ROOT/x.sh\" build", b),
            "/usr/bin/bash \"$FLUTTER_ROOT/x.sh\" build"
        );
        assert_eq!(
            sh_to_bash("a && /bin/sh -c x", b),
            "a && /usr/bin/bash -c x"
        );
        assert_eq!(
            sh_to_bash("ls /bin/shells /x/bin/sh", b),
            "ls /bin/shells /x/bin/sh"
        );
    }
}
