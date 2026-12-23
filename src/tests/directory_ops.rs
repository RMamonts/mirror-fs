use std::fs as stdfs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use nfs_mamont::auth::{AuthSysParams, Credential};
use nfs_mamont::consts::nfsv3::NFS3_COOKIEVERFSIZE;
use nfs_mamont::vfs;
use nfs_mamont::vfs::create;
use nfs_mamont::vfs::file;
use nfs_mamont::vfs::get_attr;
use nfs_mamont::vfs::link;
use nfs_mamont::vfs::lookup;
use nfs_mamont::vfs::mk_dir;
use nfs_mamont::vfs::mk_node;
use nfs_mamont::vfs::read_dir;
use nfs_mamont::vfs::read_dir_plus;
use nfs_mamont::vfs::read_link;
use nfs_mamont::vfs::remove;
use nfs_mamont::vfs::rename;
use nfs_mamont::vfs::rm_dir;
use nfs_mamont::vfs::symlink;

use crate::fs::MODE_FULL_MASK;

use super::helpers::{
    assert_wcc_present, create_dir, create_symlink, cred, default_new_attr, dir_op, expect_err,
    expect_ok, file_path, name, sized_attr, write_file, TestContext,
};

#[tokio::test]
async fn lookup_resolves_child_and_rejects_non_directory_parent() {
    let ctx = TestContext::new();
    create_dir(ctx.root_path(), "dir");
    write_file(ctx.root_path(), "dir/child.txt", b"data");
    write_file(ctx.root_path(), "plain.txt", b"data");
    let root = ctx.root_handle().await;

    let dir = expect_ok(
        lookup::Lookup::lookup(
            &ctx.fs,
            lookup::Args { parent: root.clone(), name: name("dir") },
            &cred(),
        )
        .await,
        "lookup dir should succeed",
    );
    assert!(matches!(dir.file_attr.unwrap().file_type, file::Type::Directory));

    let child = expect_ok(
        lookup::Lookup::lookup(
            &ctx.fs,
            lookup::Args { parent: dir.file, name: name("child.txt") },
            &cred(),
        )
        .await,
        "lookup child should succeed",
    );
    assert!(matches!(child.file_attr.unwrap().file_type, file::Type::Regular));

    let plain = ctx.lookup_handle(root, "plain.txt").await;
    let fail = expect_err(
        lookup::Lookup::lookup(
            &ctx.fs,
            lookup::Args { parent: plain, name: name("nope") },
            &cred(),
        )
        .await,
        "lookup through non-directory should fail",
    );
    assert_eq!(fail.error, vfs::Error::NotDir);
}

#[tokio::test]
async fn lookup_resolves_dot_and_dotdot() {
    let ctx = TestContext::new();
    create_dir(ctx.root_path(), "dir/nested");
    let root = ctx.root_handle().await;
    let dir = ctx.lookup_handle(root.clone(), "dir").await;
    let nested = ctx.lookup_handle(dir.clone(), "nested").await;

    let dot = expect_ok(
        lookup::Lookup::lookup(
            &ctx.fs,
            lookup::Args { parent: dir.clone(), name: name(".") },
            &cred(),
        )
        .await,
        "lookup '.' should resolve to the same directory",
    );
    let dir_attr = expect_ok(
        get_attr::GetAttr::get_attr(&ctx.fs, get_attr::Args { file: dir.clone() }, &cred()).await,
        "get_attr for directory should succeed",
    );
    let dot_attr = expect_ok(
        get_attr::GetAttr::get_attr(&ctx.fs, get_attr::Args { file: dot.file }, &cred()).await,
        "get_attr for '.' result should succeed",
    );
    assert_eq!(dot_attr.object.file_id, dir_attr.object.file_id);

    let dotdot = expect_ok(
        lookup::Lookup::lookup(&ctx.fs, lookup::Args { parent: nested, name: name("..") }, &cred())
            .await,
        "lookup '..' should resolve to the parent directory",
    );
    let dotdot_attr = expect_ok(
        get_attr::GetAttr::get_attr(&ctx.fs, get_attr::Args { file: dotdot.file }, &cred()).await,
        "get_attr for '..' result should succeed",
    );
    assert_eq!(dotdot_attr.object.file_id, dir_attr.object.file_id);

    let root_parent = expect_ok(
        lookup::Lookup::lookup(
            &ctx.fs,
            lookup::Args { parent: root.clone(), name: name("..") },
            &cred(),
        )
        .await,
        "lookup '..' at export root should stay on export root",
    );
    let root_attr = expect_ok(
        get_attr::GetAttr::get_attr(&ctx.fs, get_attr::Args { file: root.clone() }, &cred()).await,
        "get_attr for root should succeed",
    );
    let root_parent_attr = expect_ok(
        get_attr::GetAttr::get_attr(&ctx.fs, get_attr::Args { file: root_parent.file }, &cred())
            .await,
        "get_attr for root '..' should succeed",
    );
    assert_eq!(root_parent_attr.object.file_id, root_attr.object.file_id);
}

#[tokio::test]
async fn remove_rejects_dot_and_dotdot() {
    let ctx = TestContext::new();
    let root = ctx.root_handle().await;

    let dot_fail = expect_err(
        remove::Remove::remove(
            &ctx.fs,
            remove::Args { object: dir_op(root.clone(), ".") },
            &cred(),
        )
        .await,
        "remove '.' should be rejected",
    );
    assert_eq!(dot_fail.error, vfs::Error::InvalidArgument);

    let dotdot_fail = expect_err(
        remove::Remove::remove(&ctx.fs, remove::Args { object: dir_op(root, "..") }, &cred()).await,
        "remove '..' should be rejected",
    );
    assert_eq!(dotdot_fail.error, vfs::Error::Exist);
}

#[tokio::test]
async fn remove_deletes_file_and_invalidates_cached_handle() {
    let ctx = TestContext::new();
    write_file(ctx.root_path(), "file.txt", b"hello");
    let root = ctx.root_handle().await;
    let file_handle = ctx.lookup_handle(root.clone(), "file.txt").await;

    let success = expect_ok(
        remove::Remove::remove(&ctx.fs, remove::Args { object: dir_op(root, "file.txt") }, &cred())
            .await,
        "remove should succeed",
    );
    assert_wcc_present(&success.wcc_data);
    assert!(!ctx.root_path().join("file.txt").exists());

    let fail = expect_err(
        get_attr::GetAttr::get_attr(&ctx.fs, get_attr::Args { file: file_handle }, &cred()).await,
        "removed handle should be stale",
    );
    assert_eq!(fail.error, vfs::Error::StaleFile);
}

#[tokio::test]
async fn rename_moves_subtree_and_updates_cached_descendants() {
    let ctx = TestContext::new();
    create_dir(ctx.root_path(), "dir/nested");
    write_file(ctx.root_path(), "dir/nested/file.txt", b"hello");
    let root = ctx.root_handle().await;
    let dir_handle = ctx.lookup_handle(root.clone(), "dir").await;
    let nested_handle = ctx.lookup_handle(dir_handle, "nested").await;
    let file_handle = ctx.lookup_handle(nested_handle, "file.txt").await;

    let success = expect_ok(
        rename::Rename::rename(
            &ctx.fs,
            rename::Args { from: dir_op(root.clone(), "dir"), to: dir_op(root.clone(), "moved") },
            &cred(),
        )
        .await,
        "rename should succeed",
    );
    assert_wcc_present(&success.from_dir_wcc);
    assert_wcc_present(&success.to_dir_wcc);
    assert!(!ctx.root_path().join("dir").exists());
    assert!(ctx.root_path().join("moved/nested/file.txt").exists());

    let attr = expect_ok(
        get_attr::GetAttr::get_attr(&ctx.fs, get_attr::Args { file: file_handle }, &cred()).await,
        "cached descendant handle should remain valid after rename",
    );
    assert!(matches!(attr.object.file_type, file::Type::Regular));

    let moved = expect_ok(
        lookup::Lookup::lookup(
            &ctx.fs,
            lookup::Args { parent: root.clone(), name: super::helpers::name("moved") },
            &cred(),
        )
        .await,
        "lookup renamed directory should succeed",
    );
    assert!(matches!(moved.file_attr.unwrap().file_type, file::Type::Directory));

    let missing = expect_err(
        lookup::Lookup::lookup(&ctx.fs, lookup::Args { parent: root, name: name("dir") }, &cred())
            .await,
        "old name should be gone after rename",
    );
    assert_eq!(missing.error, vfs::Error::NoEntry);
}

#[tokio::test]
async fn removing_one_hard_link_keeps_shared_handle_valid() {
    let ctx = TestContext::new();
    write_file(ctx.root_path(), "original.txt", b"hello");
    std::fs::hard_link(ctx.root_path().join("original.txt"), ctx.root_path().join("alias.txt"))
        .unwrap();

    let root = ctx.root_handle().await;
    let original = ctx.lookup_handle(root.clone(), "original.txt").await;
    let alias = ctx.lookup_handle(root.clone(), "alias.txt").await;
    assert!(original == alias);

    let success = expect_ok(
        remove::Remove::remove(
            &ctx.fs,
            remove::Args { object: dir_op(root, "alias.txt") },
            &cred(),
        )
        .await,
        "remove hard-link alias should succeed",
    );
    assert_wcc_present(&success.wcc_data);

    let attr = expect_ok(
        get_attr::GetAttr::get_attr(&ctx.fs, get_attr::Args { file: original }, &cred()).await,
        "shared handle should remain valid through surviving link",
    );
    assert!(matches!(attr.object.file_type, file::Type::Regular));
}

#[tokio::test]
async fn rename_replaces_existing_file_atomically() {
    let ctx = TestContext::new();
    write_file(ctx.root_path(), "src.txt", b"new content");
    write_file(ctx.root_path(), "dst.txt", b"old content");
    let root = ctx.root_handle().await;

    let success = expect_ok(
        rename::Rename::rename(
            &ctx.fs,
            rename::Args {
                from: dir_op(root.clone(), "src.txt"),
                to: dir_op(root.clone(), "dst.txt"),
            },
            &cred(),
        )
        .await,
        "rename onto existing file should succeed",
    );
    assert_wcc_present(&success.from_dir_wcc);
    assert!(!ctx.root_path().join("src.txt").exists());
    assert_eq!(std::fs::read(ctx.root_path().join("dst.txt")).unwrap(), b"new content");
}

#[tokio::test]
async fn rename_replaces_empty_directory() {
    let ctx = TestContext::new();
    create_dir(ctx.root_path(), "src_dir");
    write_file(ctx.root_path(), "src_dir/file.txt", b"data");
    create_dir(ctx.root_path(), "dst_dir");
    let root = ctx.root_handle().await;

    let success = expect_ok(
        rename::Rename::rename(
            &ctx.fs,
            rename::Args {
                from: dir_op(root.clone(), "src_dir"),
                to: dir_op(root.clone(), "dst_dir"),
            },
            &cred(),
        )
        .await,
        "rename dir onto empty dir should succeed",
    );
    assert_wcc_present(&success.from_dir_wcc);
    assert!(ctx.root_path().join("dst_dir/file.txt").exists());
}

#[tokio::test]
async fn rename_rejects_type_mismatch() {
    let ctx = TestContext::new();
    write_file(ctx.root_path(), "file.txt", b"data");
    create_dir(ctx.root_path(), "dir");
    let root = ctx.root_handle().await;

    let file_to_dir = expect_err(
        rename::Rename::rename(
            &ctx.fs,
            rename::Args {
                from: dir_op(root.clone(), "file.txt"),
                to: dir_op(root.clone(), "dir"),
            },
            &cred(),
        )
        .await,
        "rename file onto directory should fail",
    );
    assert_eq!(file_to_dir.error, vfs::Error::Exist);

    let dir_to_file = expect_err(
        rename::Rename::rename(
            &ctx.fs,
            rename::Args { from: dir_op(root.clone(), "dir"), to: dir_op(root, "file.txt") },
            &cred(),
        )
        .await,
        "rename directory onto file should fail",
    );
    assert_eq!(dir_to_file.error, vfs::Error::Exist);
}

#[tokio::test]
async fn rename_self_is_noop() {
    let ctx = TestContext::new();
    write_file(ctx.root_path(), "file.txt", b"data");
    let root = ctx.root_handle().await;

    let success = expect_ok(
        rename::Rename::rename(
            &ctx.fs,
            rename::Args { from: dir_op(root.clone(), "file.txt"), to: dir_op(root, "file.txt") },
            &cred(),
        )
        .await,
        "rename file onto itself should be a no-op",
    );
    assert_wcc_present(&success.from_dir_wcc);
    assert_eq!(std::fs::read(ctx.root_path().join("file.txt")).unwrap(), b"data");
}

#[tokio::test]
async fn rm_dir_removes_empty_directory_and_rejects_non_empty_one() {
    let ctx = TestContext::new();
    create_dir(ctx.root_path(), "empty");
    create_dir(ctx.root_path(), "non-empty");
    write_file(ctx.root_path(), "non-empty/file.txt", b"data");
    let root = ctx.root_handle().await;

    let success = expect_ok(
        rm_dir::RmDir::rm_dir(
            &ctx.fs,
            rm_dir::Args { object: dir_op(root.clone(), "empty") },
            &cred(),
        )
        .await,
        "rm_dir should remove empty directories",
    );
    assert_wcc_present(&success.wcc_data);
    assert!(!ctx.root_path().join("empty").exists());

    let fail = expect_err(
        rm_dir::RmDir::rm_dir(&ctx.fs, rm_dir::Args { object: dir_op(root, "non-empty") }, &cred())
            .await,
        "rm_dir should fail for non-empty directories",
    );
    assert_eq!(fail.error, vfs::Error::NotEmpty);
}

#[tokio::test]
async fn directory_lifecycle_create_symlink_rename_and_remove() {
    let ctx = TestContext::new();
    let root = ctx.root_handle().await;

    let created = expect_ok(
        mk_dir::MkDir::mk_dir(
            &ctx.fs,
            mk_dir::Args {
                object: dir_op(root.clone(), "docs"),
                attr: super::helpers::default_new_attr(),
            },
            &cred(),
        )
        .await,
        "directory create should succeed",
    );
    let docs_handle = created.file.expect("mk_dir must return a handle");
    assert!(ctx.root_path().join("docs").is_dir());

    let link = expect_ok(
        symlink::Symlink::symlink(
            &ctx.fs,
            symlink::Args {
                object: dir_op(root.clone(), "docs-link"),
                attr: super::helpers::default_new_attr(),
                path: file_path("docs"),
            },
            &cred(),
        )
        .await,
        "directory symlink should succeed",
    );
    let link_handle = link.file.expect("symlink must return a handle");

    let target = expect_ok(
        read_link::ReadLink::read_link(&ctx.fs, read_link::Args { file: link_handle }, &cred())
            .await,
        "read_link for directory symlink should succeed",
    );
    assert_eq!(target.data.as_path(), std::path::Path::new("docs"));

    let renamed = expect_ok(
        rename::Rename::rename(
            &ctx.fs,
            rename::Args {
                from: dir_op(root.clone(), "docs"),
                to: dir_op(root.clone(), "docs-renamed"),
            },
            &cred(),
        )
        .await,
        "directory rename should succeed",
    );
    assert_wcc_present(&renamed.from_dir_wcc);
    assert!(ctx.root_path().join("docs-renamed").is_dir());

    write_file(ctx.root_path(), "docs-renamed/note.txt", b"data");
    let attr = expect_ok(
        get_attr::GetAttr::get_attr(&ctx.fs, get_attr::Args { file: docs_handle.clone() }, &cred())
            .await,
        "renamed directory handle should remain valid",
    );
    assert!(matches!(attr.object.file_type, file::Type::Directory));

    let removed_link = expect_ok(
        remove::Remove::remove(
            &ctx.fs,
            remove::Args { object: dir_op(root.clone(), "docs-link") },
            &cred(),
        )
        .await,
        "symlink removal should succeed",
    );
    assert_wcc_present(&removed_link.wcc_data);

    let removed_file = expect_ok(
        remove::Remove::remove(
            &ctx.fs,
            remove::Args { object: dir_op(docs_handle.clone(), "note.txt") },
            &cred(),
        )
        .await,
        "file inside renamed directory should be removable",
    );
    assert_wcc_present(&removed_file.wcc_data);

    let removed_dir = expect_ok(
        rm_dir::RmDir::rm_dir(
            &ctx.fs,
            rm_dir::Args { object: dir_op(root, "docs-renamed") },
            &cred(),
        )
        .await,
        "empty renamed directory should be removable",
    );
    assert_wcc_present(&removed_dir.wcc_data);
    assert!(!ctx.root_path().join("docs-renamed").exists());
}

#[tokio::test]
async fn dir_ops_reject_non_directory_and_symlink_dir_handles() {
    let ctx = TestContext::new();
    let outside = tempfile::tempdir().unwrap();
    write_file(outside.path(), "victim.txt", b"keep");
    create_dir(outside.path(), "victim-dir");
    create_symlink(ctx.root_path(), outside.path().to_str().unwrap(), "dir-link");

    let regular_path = write_file(ctx.root_path(), "plain.txt", b"data");
    std::fs::set_permissions(&regular_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    write_file(ctx.root_path(), "target.txt", b"target");
    create_dir(ctx.root_path(), "real-dir");
    write_file(ctx.root_path(), "real-dir/moveme.txt", b"move");

    let root = ctx.root_handle().await;
    let regular = ctx.lookup_handle(root.clone(), "plain.txt").await;
    let dir_link = ctx.lookup_handle(root.clone(), "dir-link").await;
    let target = ctx.lookup_handle(root.clone(), "target.txt").await;
    let real_dir = ctx.lookup_handle(root, "real-dir").await;

    let unprivileged = Credential::Sys(AuthSysParams {
        stamp: 0,
        machine_name: "mirror-fs-tests".to_owned(),
        uid: 54321,
        gid: 54321,
        gids: Vec::new(),
    });

    for non_dir in [regular.clone(), dir_link.clone()] {
        let err = expect_err(
            create::Create::create(
                &ctx.fs,
                create::Args {
                    object: dir_op(non_dir.clone(), "created.txt"),
                    how: create::How::Guarded(default_new_attr()),
                },
                &cred(),
            )
            .await,
            "create on non-directory should fail",
        );
        assert_eq!(err.error, vfs::Error::NotDir);
        assert_wcc_present(&err.wcc_data);

        let err = expect_err(
            mk_node::MkNode::mk_node(
                &ctx.fs,
                mk_node::Args {
                    object: dir_op(non_dir.clone(), "fifo"),
                    what: mk_node::What::Fifo(default_new_attr()),
                },
                &cred(),
            )
            .await,
            "mk_node on non-directory should fail",
        );
        assert_eq!(err.error, vfs::Error::NotDir);
        assert_wcc_present(&err.dir_wcc);

        let err = expect_err(
            mk_dir::MkDir::mk_dir(
                &ctx.fs,
                mk_dir::Args {
                    object: dir_op(non_dir.clone(), "subdir"),
                    attr: default_new_attr(),
                },
                &cred(),
            )
            .await,
            "mk_dir on non-directory should fail",
        );
        assert_eq!(err.error, vfs::Error::NotDir);
        assert_wcc_present(&err.dir_wcc);

        let err = expect_err(
            rm_dir::RmDir::rm_dir(
                &ctx.fs,
                rm_dir::Args { object: dir_op(non_dir.clone(), "victim-dir") },
                &cred(),
            )
            .await,
            "rm_dir on non-directory should fail",
        );
        assert_eq!(err.error, vfs::Error::NotDir);
        assert_wcc_present(&err.dir_wcc);

        let err = expect_err(
            remove::Remove::remove(
                &ctx.fs,
                remove::Args { object: dir_op(non_dir.clone(), "victim.txt") },
                &cred(),
            )
            .await,
            "remove on non-directory should fail",
        );
        assert_eq!(err.error, vfs::Error::NotDir);
        assert_wcc_present(&err.dir_wcc);

        let err = expect_err(
            symlink::Symlink::symlink(
                &ctx.fs,
                symlink::Args {
                    object: dir_op(non_dir.clone(), "new-link"),
                    attr: default_new_attr(),
                    path: file_path("target.txt"),
                },
                &cred(),
            )
            .await,
            "symlink on non-directory should fail",
        );
        assert_eq!(err.error, vfs::Error::NotDir);
        assert_wcc_present(&err.dir_wcc);

        let err = expect_err(
            link::Link::link(
                &ctx.fs,
                link::Args { file: target.clone(), link: dir_op(non_dir.clone(), "hardlink") },
                &cred(),
            )
            .await,
            "link on non-directory should fail",
        );
        assert_eq!(err.error, vfs::Error::NotDir);
        assert_wcc_present(&err.dir_wcc);

        let err = expect_err(
            rename::Rename::rename(
                &ctx.fs,
                rename::Args {
                    from: dir_op(non_dir.clone(), "victim.txt"),
                    to: dir_op(real_dir.clone(), "stolen.txt"),
                },
                &cred(),
            )
            .await,
            "rename from non-directory should fail",
        );
        assert_eq!(err.error, vfs::Error::NotDir);
        assert_wcc_present(&err.from_dir_wcc);

        let err = expect_err(
            rename::Rename::rename(
                &ctx.fs,
                rename::Args {
                    from: dir_op(real_dir.clone(), "moveme.txt"),
                    to: dir_op(non_dir.clone(), "moved.txt"),
                },
                &cred(),
            )
            .await,
            "rename into non-directory should fail",
        );
        assert_eq!(err.error, vfs::Error::NotDir);
        assert_wcc_present(&err.to_dir_wcc);

        let err = expect_err(
            rename::Rename::rename(
                &ctx.fs,
                rename::Args {
                    from: dir_op(non_dir.clone(), "same"),
                    to: dir_op(non_dir.clone(), "same"),
                },
                &cred(),
            )
            .await,
            "self-rename on non-directory should fail",
        );
        assert_eq!(err.error, vfs::Error::NotDir);

        let err = expect_err(
            read_dir::ReadDir::read_dir(
                &ctx.fs,
                read_dir::Args {
                    dir: non_dir.clone(),
                    cookie: read_dir::Cookie::new(0),
                    cookie_verifier: read_dir::CookieVerifier::new([0; NFS3_COOKIEVERFSIZE]),
                    count: 4096,
                },
                &unprivileged,
            )
            .await,
            "read_dir on non-directory should fail with NotDir before Access",
        );
        assert_eq!(err.error, vfs::Error::NotDir);

        let err = expect_err(
            read_dir_plus::ReadDirPlus::read_dir_plus(
                &ctx.fs,
                read_dir_plus::Args {
                    dir: non_dir.clone(),
                    cookie: read_dir::Cookie::new(0),
                    cookie_verifier: read_dir::CookieVerifier::new([0; NFS3_COOKIEVERFSIZE]),
                    dir_count: 0,
                    max_count: 4096,
                },
                &unprivileged,
            )
            .await,
            "read_dir_plus on non-directory should fail with NotDir before Access",
        );
        assert_eq!(err.error, vfs::Error::NotDir);

        let err = expect_err(
            lookup::Lookup::lookup(
                &ctx.fs,
                lookup::Args { parent: non_dir.clone(), name: name("victim.txt") },
                &unprivileged,
            )
            .await,
            "lookup on non-directory should fail with NotDir",
        );
        assert_eq!(err.error, vfs::Error::NotDir);
    }

    // Nothing should have been created, removed, or moved via `dir-link`.
    assert!(outside.path().join("victim.txt").exists());
    assert!(outside.path().join("victim-dir").is_dir());
    assert!(!outside.path().join("created.txt").exists());
    assert!(!outside.path().join("fifo").exists());
    assert!(!outside.path().join("subdir").exists());
    assert!(!outside.path().join("new-link").exists());
    assert!(!outside.path().join("hardlink").exists());
    assert!(!outside.path().join("moved.txt").exists());
    assert!(ctx.root_path().join("real-dir/moveme.txt").exists());
    assert!(!ctx.root_path().join("real-dir/stolen.txt").exists());
}

#[tokio::test]
async fn rename_directory_across_parents_requires_write_permission() {
    let ctx = TestContext::new();
    let src_dir_path = create_dir(ctx.root_path(), "src_dir");
    let dst_dir_path = create_dir(ctx.root_path(), "dst_dir");
    let child_dir_path = create_dir(ctx.root_path(), "src_dir/child");
    let child_file_path = write_file(ctx.root_path(), "src_dir/readonly.txt", b"data");

    std::fs::set_permissions(&src_dir_path, std::fs::Permissions::from_mode(0o777)).unwrap();
    std::fs::set_permissions(&dst_dir_path, std::fs::Permissions::from_mode(0o777)).unwrap();
    std::fs::set_permissions(&child_dir_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&child_file_path, std::fs::Permissions::from_mode(0o444)).unwrap();

    let owner_uid = std::fs::metadata(&child_dir_path).unwrap().uid();
    let caller_uid = if owner_uid == 65534 { 65533 } else { 65534 };
    let caller = Credential::Sys(AuthSysParams {
        stamp: 0,
        machine_name: "mirror-fs-tests".to_owned(),
        uid: caller_uid,
        gid: caller_uid,
        gids: Vec::new(),
    });

    let root = ctx.root_handle().await;
    let src_dir = ctx.lookup_handle(root.clone(), "src_dir").await;
    let dst_dir = ctx.lookup_handle(root, "dst_dir").await;

    // Renaming within the same parent does not modify `..`, so it succeeds.
    expect_ok(
        rename::Rename::rename(
            &ctx.fs,
            rename::Args {
                from: dir_op(src_dir.clone(), "child"),
                to: dir_op(src_dir.clone(), "child_renamed"),
            },
            &caller,
        )
        .await,
        "same-parent rename of unwritable directory should succeed",
    );
    assert!(ctx.root_path().join("src_dir/child_renamed").is_dir());

    // Reparenting an unwritable directory must fail with Access.
    let fail = expect_err(
        rename::Rename::rename(
            &ctx.fs,
            rename::Args {
                from: dir_op(src_dir.clone(), "child_renamed"),
                to: dir_op(dst_dir.clone(), "child_moved"),
            },
            &caller,
        )
        .await,
        "cross-parent rename of unwritable directory should fail",
    );
    assert_eq!(fail.error, vfs::Error::Access);
    assert!(ctx.root_path().join("src_dir/child_renamed").is_dir());
    assert!(!ctx.root_path().join("dst_dir/child_moved").exists());

    // Once writable by the caller, cross-parent directory rename succeeds.
    std::fs::set_permissions(
        ctx.root_path().join("src_dir/child_renamed"),
        std::fs::Permissions::from_mode(0o777),
    )
    .unwrap();
    expect_ok(
        rename::Rename::rename(
            &ctx.fs,
            rename::Args {
                from: dir_op(src_dir.clone(), "child_renamed"),
                to: dir_op(dst_dir.clone(), "child_moved"),
            },
            &caller,
        )
        .await,
        "cross-parent rename of writable directory should succeed",
    );
    assert!(ctx.root_path().join("dst_dir/child_moved").is_dir());

    // Non-directory cross-parent rename does not require write permission on the file.
    expect_ok(
        rename::Rename::rename(
            &ctx.fs,
            rename::Args {
                from: dir_op(src_dir, "readonly.txt"),
                to: dir_op(dst_dir, "readonly.txt"),
            },
            &caller,
        )
        .await,
        "cross-parent rename of unwritable regular file should succeed",
    );
    assert!(ctx.root_path().join("dst_dir/readonly.txt").is_file());
}

#[tokio::test]
async fn create_strips_sgid_in_setgid_dir_for_non_member() {
    let ctx = TestContext::new();
    let root = ctx.root_handle().await;

    let sgid_dir = create_dir(ctx.root_path(), "sgid");
    stdfs::set_permissions(&sgid_dir, stdfs::Permissions::from_mode(0o2777)).unwrap();
    let sgid_handle = ctx.lookup_handle(root.clone(), "sgid").await;
    let dir_gid = stdfs::metadata(&sgid_dir).unwrap().gid();

    let plain_dir = create_dir(ctx.root_path(), "plain");
    stdfs::set_permissions(&plain_dir, stdfs::Permissions::from_mode(0o0777)).unwrap();
    let plain_handle = ctx.lookup_handle(root, "plain").await;

    let outside_gid = if dir_gid == 54321 { 54322 } else { 54321 };
    let outsider = Credential::Sys(AuthSysParams {
        stamp: 0,
        machine_name: "mirror-fs-tests".to_owned(),
        uid: 54321,
        gid: outside_gid,
        gids: Vec::new(),
    });
    let member = Credential::Sys(AuthSysParams {
        stamp: 0,
        machine_name: "mirror-fs-tests".to_owned(),
        uid: 54321,
        gid: outside_gid,
        gids: vec![dir_gid],
    });

    // Unprivileged caller outside the setgid directory's group loses S_ISGID
    // on newly created regular files (Guarded and Unchecked).
    expect_ok(
        create::Create::create(
            &ctx.fs,
            create::Args {
                object: dir_op(sgid_handle.clone(), "guarded-exec"),
                how: create::How::Guarded(sized_attr(Some(0o2755), None)),
            },
            &outsider,
        )
        .await,
        "guarded create in setgid dir should succeed",
    );
    assert_eq!(
        stdfs::metadata(sgid_dir.join("guarded-exec")).unwrap().permissions().mode()
            & MODE_FULL_MASK,
        0o0755
    );

    expect_ok(
        create::Create::create(
            &ctx.fs,
            create::Args {
                object: dir_op(sgid_handle.clone(), "unchecked-noexec"),
                how: create::How::Unchecked(sized_attr(Some(0o2640), None)),
            },
            &outsider,
        )
        .await,
        "unchecked create in setgid dir should succeed",
    );
    assert_eq!(
        stdfs::metadata(sgid_dir.join("unchecked-noexec")).unwrap().permissions().mode()
            & MODE_FULL_MASK,
        0o0640
    );

    // Subdirectories still inherit S_ISGID even for an outsider.
    expect_ok(
        mk_dir::MkDir::mk_dir(
            &ctx.fs,
            mk_dir::Args {
                object: dir_op(sgid_handle.clone(), "subdir"),
                attr: sized_attr(Some(0o755), None),
            },
            &outsider,
        )
        .await,
        "mk_dir in setgid dir should succeed",
    );
    assert_eq!(
        stdfs::metadata(sgid_dir.join("subdir")).unwrap().permissions().mode() & MODE_FULL_MASK,
        0o2755
    );

    // Caller in the directory's group keeps S_ISGID.
    expect_ok(
        create::Create::create(
            &ctx.fs,
            create::Args {
                object: dir_op(sgid_handle.clone(), "member-file"),
                how: create::How::Guarded(sized_attr(Some(0o2755), None)),
            },
            &member,
        )
        .await,
        "guarded create by group member should succeed",
    );
    assert_eq!(
        stdfs::metadata(sgid_dir.join("member-file")).unwrap().permissions().mode()
            & MODE_FULL_MASK,
        0o2755
    );

    // Privileged caller keeps S_ISGID.
    expect_ok(
        create::Create::create(
            &ctx.fs,
            create::Args {
                object: dir_op(sgid_handle, "root-file"),
                how: create::How::Guarded(sized_attr(Some(0o2755), None)),
            },
            &cred(),
        )
        .await,
        "guarded create by privileged caller should succeed",
    );
    assert_eq!(
        stdfs::metadata(sgid_dir.join("root-file")).unwrap().permissions().mode() & MODE_FULL_MASK,
        0o2755
    );

    // In a non-setgid directory the file gets the caller's own group, so S_ISGID is kept.
    expect_ok(
        create::Create::create(
            &ctx.fs,
            create::Args {
                object: dir_op(plain_handle, "plain-file"),
                how: create::How::Guarded(sized_attr(Some(0o2755), None)),
            },
            &outsider,
        )
        .await,
        "guarded create in non-setgid dir should succeed",
    );
    assert_eq!(
        stdfs::metadata(plain_dir.join("plain-file")).unwrap().permissions().mode()
            & MODE_FULL_MASK,
        0o2755
    );
}
