use anyhow::{Context, Result};
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

pub fn java_executable_file(java_dir: &Path) -> PathBuf {
    if cfg!(windows) {
        java_dir.join("bin/javaw.exe")
    } else {
        java_dir.join("bin/java")
    }
}

pub fn relaunch_using_java(java_dir: &Path) -> Result<()> {
    let java_exe = java_executable_file(java_dir);

    let current_exe = env::current_exe()?;
    let args: Vec<_> = env::args_os().skip(1).collect();

    Command::new(&java_exe)
        .arg("-Dlauncher.noJavaCheck=true")
        .arg("-jar")
        .arg(current_exe)
        .args(args)
        .spawn() // not waiting intentionally
        .with_context(|| format!("Cannot start {}", java_exe.display()))?;

    Ok(())
}
