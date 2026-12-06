use std::fs;
use std::path::{Path, PathBuf};

use nfs_mamont::vfs;
use nfs_mamont::vfs::file;

use crate::fs_map::{FsMap, HandleCandidates, ObjectKey};

use super::helpers::expect_err;

fn ensure_path(fs_map: &mut FsMap, path: &Path) -> Result<file::Handle, vfs::Error> {
    let relative = fs_map.relative_path(path)?;
    let key = ObjectKey::for_path(path)?;
    Ok(fs_map.ensure_handle_for_relative(relative, key))
}

#[test]
fn root_handle_and_reused_handles() {
    let tempdir = tempfile::tempdir().unwrap();
    let mut fs_map = FsMap::new(tempdir.path().to_path_buf());

    let root_handle = fs_map.root_handle();
    assert_eq!(
        fs_map.candidate_paths_for_handle(&root_handle).unwrap(),
        HandleCandidates::Root(tempdir.path().to_path_buf())
    );
    assert_eq!(
        fs_map.lookup_handle(Path::new(""), ObjectKey { dev: 0, ino: 0 }),
        Some(root_handle)
    );

    let child = tempdir.path().join("nested/file.txt");
    fs::create_dir_all(child.parent().unwrap()).unwrap();
    fs::write(&child, b"hello").unwrap();
    let key = ObjectKey::for_path(&child).unwrap();
    let rel = fs_map.relative_path(&child).unwrap();

    assert_eq!(fs_map.lookup_handle(&rel, key), None);
    let first = fs_map.ensure_handle_for_relative(rel.clone(), key);
    let second = fs_map.ensure_handle_for_relative(rel.clone(), key);
    assert_eq!(first, second);
    assert_eq!(fs_map.lookup_handle(&rel, key).as_ref(), Some(&first));
    assert_eq!(
        fs_map.lookup_handle(&rel, ObjectKey { dev: key.dev, ino: key.ino.wrapping_add(1) }),
        None
    );
    assert_eq!(
        fs_map.candidate_paths_for_handle(&first).unwrap(),
        HandleCandidates::Paths { key, paths: vec![child] }
    );

    let outside = tempdir.path().parent().unwrap().join("outside.txt");
    let error = expect_err(fs_map.relative_path(&outside), "outside path must fail");
    assert_eq!(error, vfs::Error::BadFileHandle);
}

#[test]
fn remove_path_invalidates_subtree_handles() {
    let tempdir = tempfile::tempdir().unwrap();
    let mut fs_map = FsMap::new(tempdir.path().to_path_buf());

    let dir = tempdir.path().join("dir");
    let child = dir.join("child.txt");
    fs::create_dir_all(&dir).unwrap();
    fs::write(&child, b"hello").unwrap();
    let dir_handle = ensure_path(&mut fs_map, &dir).unwrap();
    let child_handle = ensure_path(&mut fs_map, &child).unwrap();

    fs_map.remove_path(&dir);

    assert_eq!(fs_map.candidate_paths_for_handle(&dir_handle).unwrap_err(), vfs::Error::StaleFile);
    assert_eq!(
        fs_map.candidate_paths_for_handle(&child_handle).unwrap_err(),
        vfs::Error::StaleFile
    );
}

#[test]
fn rename_path_moves_cached_descendants() {
    let tempdir = tempfile::tempdir().unwrap();
    let mut fs_map = FsMap::new(tempdir.path().to_path_buf());

    let from = tempdir.path().join("dir");
    let child_from = from.join("child.txt");
    let to = tempdir.path().join("moved");
    let child_to = to.join("child.txt");
    fs::create_dir_all(&from).unwrap();
    fs::write(&child_from, b"hello").unwrap();

    let dir_key = ObjectKey::for_path(&from).unwrap();
    let child_key = ObjectKey::for_path(&child_from).unwrap();
    let dir_handle = ensure_path(&mut fs_map, &from).unwrap();
    let child_handle = ensure_path(&mut fs_map, &child_from).unwrap();

    fs::rename(&from, &to).unwrap();
    fs_map.rename_path(&from, &to).unwrap();

    assert_eq!(
        fs_map.candidate_paths_for_handle(&dir_handle).unwrap(),
        HandleCandidates::Paths { key: dir_key, paths: vec![to] }
    );
    assert_eq!(
        fs_map.candidate_paths_for_handle(&child_handle).unwrap(),
        HandleCandidates::Paths { key: child_key, paths: vec![child_to] }
    );
}

#[test]
fn decode_handle_zero_returns_bad_file_handle() {
    let tempdir = tempfile::tempdir().unwrap();
    let fs_map = FsMap::new(tempdir.path().to_path_buf());

    let zero_handle = file::Handle::new(file::BackendId::new(0, 0), [0u8; 8]);
    assert_eq!(
        fs_map.candidate_paths_for_handle(&zero_handle).unwrap_err(),
        vfs::Error::BadFileHandle
    );

    let wrong_backend = file::Handle::new(file::BackendId::new(1, 0), 1u64.to_be_bytes());
    assert_eq!(
        fs_map.candidate_paths_for_handle(&wrong_backend).unwrap_err(),
        vfs::Error::StaleFile
    );
}

#[test]
fn hard_links_share_same_handle() {
    let tempdir = tempfile::tempdir().unwrap();
    let original = tempdir.path().join("original.txt");
    let alias = tempdir.path().join("alias.txt");
    fs::write(&original, b"hello").unwrap();
    fs::hard_link(&original, &alias).unwrap();

    let mut fs_map = FsMap::new(tempdir.path().to_path_buf());
    let key = ObjectKey::for_path(&original).unwrap();
    let original_handle = ensure_path(&mut fs_map, &original).unwrap();

    // Unregistered alias misses the read-only lookup fast path until ensured.
    let alias_rel = fs_map.relative_path(&alias).unwrap();
    assert_eq!(fs_map.lookup_handle(&alias_rel, key), None);

    let alias_handle = ensure_path(&mut fs_map, &alias).unwrap();
    assert_eq!(original_handle, alias_handle);
    assert_eq!(fs_map.lookup_handle(&alias_rel, key).as_ref(), Some(&original_handle));
    assert_eq!(
        fs_map.candidate_paths_for_handle(&original_handle).unwrap(),
        HandleCandidates::Paths { key, paths: vec![alias, original] }
    );
}

#[test]
fn removing_one_hard_link_keeps_handle_alive_if_another_path_is_cached() {
    let tempdir = tempfile::tempdir().unwrap();
    let original = tempdir.path().join("original.txt");
    let alias = tempdir.path().join("alias.txt");
    fs::write(&original, b"hello").unwrap();
    fs::hard_link(&original, &alias).unwrap();

    let mut fs_map = FsMap::new(tempdir.path().to_path_buf());
    let key = ObjectKey::for_path(&original).unwrap();
    let handle = ensure_path(&mut fs_map, &original).unwrap();
    let alias_handle = ensure_path(&mut fs_map, &alias).unwrap();
    assert_eq!(handle, alias_handle);

    fs_map.remove_path(&alias);

    assert_eq!(
        fs_map.candidate_paths_for_handle(&handle).unwrap(),
        HandleCandidates::Paths { key, paths: vec![original] }
    );
}

#[test]
fn ensure_handles_for_paths_registers_batch_and_reports_invalid_paths() {
    let tempdir = tempfile::tempdir().unwrap();
    let root = tempdir.path().to_path_buf();
    let a = root.join("a.txt");
    let b = root.join("b.txt");
    let link = root.join("a_link.txt");
    let outside = PathBuf::from("/outside/export/file.txt");

    fs::write(&a, b"a").unwrap();
    fs::write(&b, b"b").unwrap();
    fs::hard_link(&a, &link).unwrap();

    let key_root = ObjectKey::for_path(&root).unwrap();
    let key_a = ObjectKey::for_path(&a).unwrap();
    let key_b = ObjectKey::for_path(&b).unwrap();

    let mut fs_map = FsMap::new(root.clone());
    let results = fs_map.ensure_handles_for_paths(&[
        (root, key_root),
        (a.clone(), key_a),
        (link.clone(), key_a),
        (outside, ObjectKey { dev: 0, ino: 0 }),
        (b.clone(), key_b),
    ]);

    assert_eq!(results.len(), 5);
    assert_eq!(results[0].as_ref().unwrap(), &fs_map.root_handle());
    let handle_a = results[1].as_ref().unwrap();
    let handle_link = results[2].as_ref().unwrap();
    assert_eq!(handle_a, handle_link);
    assert_eq!(results[3].as_ref().unwrap_err(), &vfs::Error::BadFileHandle);
    let handle_b = results[4].as_ref().unwrap();
    assert_ne!(handle_a, handle_b);

    assert_eq!(
        fs_map.candidate_paths_for_handle(handle_a).unwrap(),
        HandleCandidates::Paths { key: key_a, paths: vec![a, link] }
    );
    assert_eq!(
        fs_map.candidate_paths_for_handle(handle_b).unwrap(),
        HandleCandidates::Paths { key: key_b, paths: vec![b] }
    );
}
