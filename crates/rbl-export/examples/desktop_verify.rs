//! Independent read-back for disposable desktop-test export destinations.
#![allow(clippy::print_stdout)]
use std::path::PathBuf;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(args.next().ok_or("usage: desktop_verify <destination> [--catalogs-only]")?);
    if args.next().is_some_and(|arg| arg == "--catalogs-only") {
        println!("{}", serde_json::to_string(&rbl_export::catalogs::inspect(&root))?);
        return Ok(());
    }
    let verified = rbl_export::verify(&root)?;
    if !verified.is_ok() { return Err(format!("export verification failed: {verified:?}").into()); }
    let snapshot = rbl_export::snapshot::Snapshot::read(&root)?;
    println!("{}", serde_json::json!({ "verified": true, "snapshot": snapshot, "catalogs": verified.catalogs }));
    Ok(())
}
