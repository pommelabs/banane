//! Prints the objects in a compiled nib.
fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("usage: nib-dump <file.nib>");
    let a = nib_archive::Archive::parse(&std::fs::read(path)?)?;
    print!("{}", a.dump());
    Ok(())
}
