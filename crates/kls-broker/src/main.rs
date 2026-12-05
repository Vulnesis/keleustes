//! `kls-broker` entry point. The broker supervises model servers as Unix
//! process groups, so it builds for Linux and macOS only.

#[cfg(unix)]
mod cli;

#[cfg(unix)]
fn main() -> anyhow::Result<()> {
    cli::main()
}

#[cfg(not(unix))]
fn main() {
    eprintln!("kls-broker runs on Linux and macOS");
    std::process::exit(2);
}
