//! The directories a tool itself shows it rebuilds: one it marked with a `CACHEDIR.TAG`, or
//! one whose tool documents that it is rebuilt from the manifest beside it. A name alone
//! shows nothing, and nothing is asked about a file.

use std::io::Read;
use std::path::Path;

/// <https://bford.info/cachedir/>
const SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// A directory, and the manifest that stands beside the first of its parts. Cargo, npm and
/// Bundler document these three as output of that manifest.
const PAIRS: &[(&[&str], &str)] =
    &[(&["target"], "Cargo.toml"), (&["node_modules"], "package.json"), (&["vendor", "bundle"], "Gemfile")];

fn is_marked(dir: &Path) -> bool {
    let tag = dir.join("CACHEDIR.TAG");
    let mut start = Vec::new();
    std::fs::symlink_metadata(&tag).is_ok_and(|meta| meta.is_file())
        && std::fs::File::open(&tag).and_then(|file| file.take(SIGNATURE.len() as u64).read_to_end(&mut start)).is_ok()
        && start == SIGNATURE
}

/// Whether the directory `rel` below `root` is shown to be rebuilt. An unreadable mark or
/// manifest shows nothing.
pub(crate) fn directory(root: &Path, rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    is_marked(&root.join(rel))
        || PAIRS.iter().any(|(directory, manifest)| {
            parts.strip_suffix(*directory).is_some_and(|above| root.join(above.join("/")).join(manifest).is_file())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(files: &[(&str, &[u8])]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (rel, contents) in files {
            let path = root.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
        root
    }

    #[test]
    fn a_directory_is_rebuilt_only_with_its_mark_or_manifest() {
        let cases = [
            ("app/target", "app/Cargo.toml"),
            ("app/node_modules", "app/package.json"),
            ("app/vendor/bundle", "app/Gemfile"),
        ];
        for (dir, manifest) in cases {
            assert!(!directory(folder(&[]).path(), dir), "{dir} by name");
            assert!(directory(folder(&[(manifest, b"")]).path(), dir), "{dir} with {manifest}");
        }
        assert!(directory(folder(&[("odd/CACHEDIR.TAG", SIGNATURE)]).path(), "odd"));
        assert!(!directory(folder(&[("odd/CACHEDIR.TAG", b"Signature: other")]).path(), "odd"));
        assert!(!directory(folder(&[("Cargo.toml", b"")]).path(), "app/target"));
        assert!(!directory(folder(&[("package.json", b"")]).path(), "target"));
        assert!(!directory(folder(&[("Gemfile", b"")]).path(), "bundle"));
    }
}
