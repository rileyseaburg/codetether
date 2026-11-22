//! Package database migrations with the executable using only the standard library.
use std::{env, fs, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    let directory = root.join("../a2a_server/migrations");
    // Directory tracking also detects newly added or removed migrations.
    println!("cargo:rerun-if-changed={}", directory.display());
    let mut paths = Vec::new();
    for entry in fs::read_dir(&directory).expect("migration directory") {
        let entry = entry.expect("migration entry");
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let bytes = name.as_bytes();
        if bytes.len() < 8
            || !bytes[..3].iter().all(u8::is_ascii_digit)
            || bytes[3] != b'_'
            || !name.ends_with(".sql")
        {
            continue;
        }
        assert!(
            entry.file_type().expect("migration type").is_file(),
            "migration must be a regular file"
        );
        let path = entry.path();
        assert!(
            entry.metadata().expect("migration metadata").len() <= 16 * 1024 * 1024,
            "migration exceeds size limit"
        );
        let sql = fs::read_to_string(&path).expect("UTF-8 migration");
        assert!(!sql.contains('\0'), "migration contains NUL");
        paths.push(path);
    }
    paths.sort();
    assert!(!paths.is_empty(), "cannot build without migrations");
    let mut generated = String::from("const BUNDLED: &[(&str, &str)] = &[\n");
    for path in paths {
        let name = path.file_stem().unwrap().to_str().unwrap();
        generated.push_str(&format!(
            "({name:?}, include_str!({:?})),\n",
            path.to_str().expect("UTF-8 path")
        ));
    }
    generated.push_str("];\n");
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("build output"));
    fs::write(output.join("bundled_migrations.rs"), generated).expect("write bundled migrations");
}
