//! Clone an existing compact SQLite snapshot for a different semantic model.
//! Never opens the source writable, loads models, or starts a build worker.
use anyhow::{Context, Result};
use std::path::PathBuf;
use vision_core::compact::clone_semantic_index;

fn option(args: &[String], name: &str) -> Result<PathBuf> {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| PathBuf::from(&pair[1]))
        .with_context(|| format!("{name} required"))
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let source = option(&args, "--source")?;
    let destination = option(&args, "--data")?;
    eprintln!("Creating independent semantic index snapshot; source remains read-only.");
    let report = clone_semantic_index(&source, &destination)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
