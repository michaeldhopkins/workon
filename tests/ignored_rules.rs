//! Whether an ignored file is work is decided in `src/ignored.rs` alone. A path that asks
//! for a folder's ignored files and decides for itself fails here.

use std::path::{Path, PathBuf};

fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|end| end == "rs") {
            found.push(path);
        }
    }
}

#[test]
fn ignored_files_are_judged_in_one_place() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    let mut listing = Vec::new();
    for path in files {
        let name = path.strip_prefix(&src).unwrap().to_str().unwrap().replace('\\', "/");
        let text = std::fs::read_to_string(&path).unwrap();
        if name != "ignored.rs" {
            for rule in ["remade::directory", ".covers(&rel)", "meta.made.get", ".made.get("] {
                let own_tests = name == "remade.rs" || name == "disposable.rs";
                assert!(own_tests || !text.contains(rule), "{name} applies `{rule}` itself");
            }
        }
        // `reader.rs` is where git's answer is taken apart.
        if name != "unmerged/reader.rs" && (text.contains("found.ignored") || text.contains(")?.ignored")) {
            assert!(text.contains("ignored::lost("), "{name} reads ignored files without `ignored::lost`");
            listing.push(name);
        }
    }
    listing.sort();
    assert_eq!(listing, ["unmerged/folder.rs", "unmerged/inside.rs", "unmerged/orphan.rs"]);
}
