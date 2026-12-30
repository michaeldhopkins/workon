//! Provisioning and copying write workspace files only through `src/ws_write.rs`,
//! which never opens a link for writing and never leaves the workspace.

use std::path::{Path, PathBuf};

const DIRECT: [&str; 3] = ["fs::write(", "File::create", "OpenOptions"];

/// Lines that write outside any workspace: the file, and a piece of the line.
const ELSEWHERE: [(&str, &str); 2] = [
    // The Rails suffix script, in workon's own data folder.
    ("src/provision/rails_suffix.rs", "fs::write(&tmp, SCRIPT)"),
    // The Windows lock file, in the temporary folder.
    ("src/generated.rs", "OpenOptions::new().create(true).write(true).open(lock_path)"),
];

fn rust_files(path: &Path) -> Vec<PathBuf> {
    if path.is_file() {
        return vec![path.to_path_buf()];
    }
    std::fs::read_dir(path).unwrap().flat_map(|entry| rust_files(&entry.unwrap().path())).collect()
}

#[test]
fn nothing_in_the_provision_and_copy_paths_writes_a_file_directly() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let paths = ["src/provision", "src/copy_ignored", "src/copy_ignored.rs", "src/generated.rs", "src/workspace.rs"];
    let mut found = Vec::new();
    for file in paths.iter().flat_map(|path| rust_files(&root.join(path))) {
        let name = file.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
        let text = std::fs::read_to_string(&file).unwrap();
        let production = text.split("#[cfg(test)]\nmod tests").next().unwrap();
        for line in production.lines().filter(|line| DIRECT.iter().any(|call| line.contains(call))) {
            if !ELSEWHERE.iter().any(|(file, piece)| *file == name && line.contains(piece)) {
                found.push(format!("{name}: {}", line.trim()));
            }
        }
    }
    assert!(found.is_empty(), "write workspace files through ws_write::write:\n{}", found.join("\n"));
}
