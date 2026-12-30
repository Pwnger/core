// Embeds every catalogue from `po/`: a new language is a new file and nothing else.
// The programs use this very file through `include!`.
use std::{env, fs, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let po = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?).join("po");
    println!("cargo::rerun-if-changed={}", po.display());
    let mut files: Vec<PathBuf> =
        fs::read_dir(po)?.map(|f| Ok(f?.path())).collect::<std::io::Result<_>>()?;
    files.retain(|f| f.extension().is_some_and(|e| e == "po"));
    files.sort();
    let rows = files.iter().filter_map(|f| {
        Some(format!("({:?}, include_str!({:?})),", f.file_stem()?.to_str()?, f.to_str()?))
    });
    let rows: String = rows.collect();
    fs::write(PathBuf::from(env::var("OUT_DIR")?).join("po.rs"), format!("&[{rows}]"))?;
    Ok(())
}
