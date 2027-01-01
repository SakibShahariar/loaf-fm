use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn temp_dir(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "loaf-archive-ops-{}-{label}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

fn make_tar(source: &Path, archive: &Path) {
    let status = Command::new("tar")
        .args(["-czf"])
        .arg(archive)
        .arg("-C")
        .arg(source)
        .arg(".")
        .status()
        .expect("tar is installed in the GTK CI image");
    assert!(status.success());
}

#[test]
fn staged_extract_places_files_without_overwriting() {
    let root = temp_dir("conflict");
    let source = root.join("source");
    let destination = root.join("destination");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&destination).unwrap();
    fs::write(source.join("data.txt"), b"archive").unwrap();
    fs::write(destination.join("data.txt"), b"existing").unwrap();
    let archive = root.join("sample.tar.gz");
    make_tar(&source, &archive);
    let listed = loaf_core::archive::with_implied_dirs(
        loaf_core::archive::list(&archive, "").unwrap()
    );
    assert!(listed.iter().any(|entry| entry.path.ends_with("data.txt") && !entry.is_dir));

    let (created, failed) = loaf_core::archive_ops::extract_safely(
        &archive,
        &destination,
        false,
        "",
        &|| false,
    ).unwrap();
    assert!(failed.is_none());
    assert_eq!(created.len(), 1);
    assert_eq!(fs::read(destination.join("data.txt")).unwrap(), b"existing");
    assert_eq!(fs::read(&created[0]).unwrap(), b"archive");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn staged_extract_can_wrap_multiple_members_in_archive_named_folder() {
    let root = temp_dir("folder");
    let source = root.join("source");
    let destination = root.join("destination");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&destination).unwrap();
    fs::write(source.join("one.txt"), b"one").unwrap();
    fs::write(source.join("two.txt"), b"two").unwrap();
    let archive = root.join("project.tar.gz");
    make_tar(&source, &archive);

    let (created, failed) = loaf_core::archive_ops::extract_safely(
        &archive,
        &destination,
        true,
        "",
        &|| false,
    ).unwrap();
    assert!(failed.is_none());
    assert_eq!(created, vec![destination.join("project")]);
    assert_eq!(fs::read(destination.join("project/one.txt")).unwrap(), b"one");
    assert_eq!(fs::read(destination.join("project/two.txt")).unwrap(), b"two");
    fs::remove_dir_all(root).unwrap();
}
