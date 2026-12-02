//! `command`: the shell builtin as a program, as macOS has it in
//! /usr/bin/command. Scripts that run it without a shell find it there:
//! React Native's CocoaPods setup runs `command -v ccache` from Ruby, which
//! executes the program directly. Linux distributions don't ship one.

use anyhow::{anyhow, Context, Result};
use std::path::PathBuf;
use std::process::Command;

pub fn main(args: Vec<String>) -> Result<u8> {
    let shell = if cfg!(windows) {
        super::sh::find()
            .ok_or_else(|| anyhow!("command needs Git for Windows' bash; install Git"))?
    } else {
        PathBuf::from("/bin/sh")
    };
    let status = Command::new(&shell)
        .arg("-c")
        .arg(r#"command "$@""#)
        .arg("command")
        .args(&args[1..])
        .status()
        .with_context(|| format!("running {}", shell.display()))?;
    Ok(status.code().unwrap_or(1).clamp(0, 255) as u8)
}
