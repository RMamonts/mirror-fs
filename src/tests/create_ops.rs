use std::fs as stdfs;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::PathBuf;

use nfs_mamont::auth::{AuthSysParams, Credential};
use nfs_mamont::consts::nfsv3::NFS3_CREATEVERFSIZE;
use nfs_mamont::vfs;
use nfs_mamont::vfs::commit;
use nfs_mamont::vfs::create;
use nfs_mamont::vfs::file;
use nfs_mamont::vfs::get_attr;
use nfs_mamont::vfs::link;
use nfs_mamont::vfs::mk_dir;
use nfs_mamont::vfs::mk_node;
use nfs_mamont::vfs::read;
use nfs_mamont::vfs::remove;
use nfs_mamont::vfs::set_attr;
use nfs_mamont::vfs::symlink;
use nfs_mamont::vfs::write;

use crate::fs::{MODE_FULL_MASK, MODE_RWX_MASK};

use super::helpers::{
    alloc_slice, assert_wcc_present, create_dir, create_symlink, cred, default_new_attr, dir_op,
    expect_err, expect_ok, file_path, sized_attr, slice_from_bytes, slice_to_vec, write_file,
    TestContext,
};

#[tokio::test]
async fn create_supports_unchecked_guarded_and_exclusive() {
    let ctx = TestContext::new();
    let root = ctx.root_handle().await;

    let unchecked = expect_ok(
        create::Create::create(
            &ctx.fs,
            create::Args {
                object: dir_op(root.clone(), "alpha.txt"),
                how: create::How::Unchecked(sized_attr(Some(0o640), Some(5))),
            },
            &cred(),
        )
        .await,
        "unchecked create should succeed",
    );
    assert!(unchecked.file.is_some());
    assert!(matches!(unchecked.attr.unwrap().file_type, file::Type::Regular));
    assert_wcc_present(&unchecked.wcc_data);
    let alpha_meta = stdfs::metadata(ctx.root_path().join("alpha.txt")).unwrap();
    assert_eq!(alpha_meta.len(), 5);
    assert_eq!(alpha_meta.permissions().mode() & MODE_RWX_MASK, 0o640);

    let unchecked_existing = expect_ok(
        create::Create::create(
            &ctx.fs,
            create::Args {
                object: dir_op(root.clone(), "alpha.txt"),
                how: create::How::Unchecked(sized_attr(Some(0o600), Some(2))),
            },
            &cred(),
        )
        .await,
        "unchecked create should update existing file",
    );
    assert!(unchecked_existing.file.is_some());
    let alpha_meta = stdfs::metadata(ctx.root_path().join("alpha.txt")).unwrap();
    assert_eq!(alpha_meta.len(), 2);
    assert_eq!(alpha_meta.permissions().mode() & MODE_RWX_MASK, 0o600);

    let guarded_fail = expect_err(
        create::Create::create(
            &ctx.fs,
            create::Args {
                object: dir_op(root.clone(), "alpha.txt"),
                how: create::How::Guarded(default_new_attr()),
            },
            &cred(),
        )
        .await,
        "guarded create should fail for existing file",
    );
    assert_eq!(guarded_fail.error, vfs::Error::Exist);
    assert_wcc_present(&guarded_fail.wcc_data);

    let exclusive = expect_ok(
        create::Create::create(
            &ctx.fs,
            create::Args {
                object: dir_op(root.clone(), "beta.txt"),
                how: create::How::Exclusive(create::Verifier([7u8; NFS3_CREATEVERFSIZE])),
            },
            &cred(),
        )
        .await,
        "exclusive create should succeed",
    );
    assert!(exclusive.file.is_some());
    assert_eq!(stdfs::metadata(ctx.root_path().join("beta.txt")).unwrap().len(), 0);

    // Idempotent retry with the SAME verifier should succeed (RFC 1813 §3.3.8)
    let retry = expect_ok(
        create::Create::create(
            &ctx.fs,
            create::Args {
                object: dir_op(root.clone(), "beta.txt"),
                how: create::How::Exclusive(create::Verifier([7u8; NFS3_CREATEVERFSIZE])),
            },
            &cred(),
        )
        .await,
        "exclusive create retry with same verifier should succeed",
    );
    assert!(retry.file.is_some());

    // Retry with a DIFFERENT verifier should fail with Exist
    let different = expect_err(
        create::Create::create(
            &ctx.fs,
            create::Args {
                object: dir_op(root, "beta.txt"),
                how: create::How::Exclusive(create::Verifier([99u8; NFS3_CREATEVERFSIZE])),
            },
            &cred(),
        )
        .await,
        "exclusive create retry with different verifier should fail",
    );
    assert_eq!(different.error, vfs::Error::Exist);
}

#[tokio::test]
async fn link_creates_hard_link_and_rejects_directory() {
    let ctx = TestContext::new();
    write_file(ctx.root_path(), "original.txt", b"hello");
    create_dir(ctx.root_path(), "dir");
    let root = ctx.root_handle().await;
    let original = ctx.lookup_handle(root.clone(), "original.txt").await;
    let dir = ctx.lookup_handle(root.clone(), "dir").await;

    let success = expect_ok(
        link::Link::link(
            &ctx.fs,
            link::Args { file: original, link: dir_op(root.clone(), "alias.txt") },
            &cred(),
        )
        .await,
        "hard link should succeed",
    );
    assert!(success.file_attr.is_some());
    assert_wcc_present(&success.dir_wcc);

    let original_meta = stdfs::metadata(ctx.root_path().join("original.txt")).unwrap();
    let alias_meta = stdfs::metadata(ctx.root_path().join("alias.txt")).unwrap();
    assert_eq!(original_meta.ino(), alias_meta.ino());
    assert_eq!(original_meta.nlink(), 2);

    let fail = expect_err(
        link::Link::link(
            &ctx.fs,
            link::Args { file: dir, link: dir_op(root, "dir-link") },
            &cred(),
        )
        .await,
        "linking directories should fail",
    );
    assert_eq!(fail.error, vfs::Error::InvalidArgument);
}

#[tokio::test]
async fn mk_dir_creates_directory_and_applies_mode() {
    let ctx = TestContext::new();
    let root = ctx.root_handle().await;

    let success = expect_ok(
        mk_dir::MkDir::mk_dir(
            &ctx.fs,
            mk_dir::Args {
                object: dir_op(root.clone(), "child"),
                attr: sized_attr(Some(0o750), None),
            },
            &cred(),
        )
        .await,
        "mk_dir should succeed",
    );
    assert!(success.file.is_some());
    assert!(matches!(success.attr.unwrap().file_type, file::Type::Directory));
    assert_wcc_present(&success.wcc_data);
    let meta = stdfs::metadata(ctx.root_path().join("child")).unwrap();
    assert!(meta.is_dir());
    assert_eq!(meta.permissions().mode() & MODE_RWX_MASK, 0o750);
}

#[tokio::test]
async fn mk_node_creates_fifo_and_socket_and_restricts_devices() {
    let ctx = TestContext::new();
    let root = ctx.root_handle().await;

    for (what, name, expected_type) in [
        (mk_node::What::Fifo(sized_attr(Some(0o640), None)), "node-fifo", file::Type::Fifo),
        (mk_node::What::Socket(sized_attr(Some(0o640), None)), "node-socket", file::Type::Socket),
    ] {
        let success = expect_ok(
            mk_node::MkNode::mk_node(
                &ctx.fs,
                mk_node::Args { object: dir_op(root.clone(), name), what },
                &cred(),
            )
            .await,
            &format!("mk_node {name} should succeed"),
        );
        let handle = success.file.expect("mk_node should return a file handle");
        let attr = success.attr.expect("mk_node should return attrs");
        assert_wcc_present(&success.wcc_data);
        let meta = stdfs::symlink_metadata(ctx.root_path().join(name)).unwrap();
        match expected_type {
            file::Type::Fifo => {
                assert!(matches!(attr.file_type, file::Type::Fifo));
                assert!(meta.file_type().is_fifo());
            }
            file::Type::Socket => {
                assert!(matches!(attr.file_type, file::Type::Socket));
                assert!(meta.file_type().is_socket());
            }
            _ => unreachable!(),
        }
        assert_eq!(meta.permissions().mode() & MODE_RWX_MASK, 0o640);

        // Truncating a FIFO or socket must fail with InvalidArgument without opening it.
        let fail = expect_err(
            set_attr::SetAttr::set_attr(
                &ctx.fs,
                set_attr::Args { file: handle, new_attr: sized_attr(None, Some(0)), guard: None },
                &cred(),
            )
            .await,
            &format!("set_attr size on {name} should fail"),
        );
        assert_eq!(fail.error, vfs::Error::InvalidArgument);
    }

    // Device nodes need privileges, even in a directory the caller may write.
    stdfs::set_permissions(ctx.root_path(), stdfs::Permissions::from_mode(MODE_RWX_MASK)).unwrap();
    let user = Credential::Sys(AuthSysParams {
        stamp: 0,
        machine_name: "mirror-fs-tests".to_owned(),
        uid: 54321,
        gid: 54321,
        gids: Vec::new(),
    });
    for (what, name) in [
        (mk_node::What::Char(default_new_attr(), file::Device { major: 1, minor: 3 }), "node-char"),
        (
            mk_node::What::Block(default_new_attr(), file::Device { major: 1, minor: 3 }),
            "node-block",
        ),
    ] {
        let err = expect_err(
            mk_node::MkNode::mk_node(
                &ctx.fs,
                mk_node::Args { object: dir_op(root.clone(), name), what },
                &user,
            )
            .await,
            &format!("mk_node {name} should need privileges"),
        );
        assert_eq!(err.error, vfs::Error::Permission);
    }
}

#[tokio::test]
async fn set_attr_updates_size_and_honors_guard() {
    let ctx = TestContext::new();
    write_file(ctx.root_path(), "file.txt", b"hello");
    let root = ctx.root_handle().await;
    let handle = ctx.lookup_handle(root, "file.txt").await;
    let current = expect_ok(
        get_attr::GetAttr::get_attr(&ctx.fs, get_attr::Args { file: handle.clone() }, &cred())
            .await,
        "get_attr should succeed before set_attr",
    );

    let success = expect_ok(
        set_attr::SetAttr::set_attr(
            &ctx.fs,
            set_attr::Args {
                file: handle.clone(),
                new_attr: sized_attr(Some(0o600), Some(2)),
                guard: Some(set_attr::Guard { ctime: current.object.ctime }),
            },
            &cred(),
        )
        .await,
        "set_attr should succeed with matching guard",
    );
    assert_wcc_present(&success.wcc_data);
    let meta = stdfs::metadata(ctx.root_path().join("file.txt")).unwrap();
    assert_eq!(meta.len(), 2);
    assert_eq!(meta.permissions().mode() & MODE_RWX_MASK, 0o600);

    let wrong_guard = file::Time {
        seconds: current.object.ctime.seconds.saturating_add(1),
        nanos: current.object.ctime.nanos,
    };
    let fail = expect_err(
        set_attr::SetAttr::set_attr(
            &ctx.fs,
            set_attr::Args {
                file: handle,
                new_attr: sized_attr(None, Some(1)),
                guard: Some(set_attr::Guard { ctime: wrong_guard }),
            },
            &cred(),
        )
        .await,
        "set_attr should fail with stale guard",
    );
    assert_eq!(fail.error, vfs::Error::NotSync);
    assert_eq!(stdfs::metadata(ctx.root_path().join("file.txt")).unwrap().len(), 2);
}

#[tokio::test]
async fn set_attr_and_create_do_not_follow_symlinks() {
    let ctx = TestContext::new();
    // A file outside the export, reachable through a symlink inside it.
    let outside = tempfile::tempdir().unwrap();
    let target = write_file(outside.path(), "secret", b"secret");
    stdfs::set_permissions(&target, stdfs::Permissions::from_mode(0o600)).unwrap();
    create_symlink(ctx.root_path(), target.to_str().unwrap(), "link");
    let dangling = outside.path().join("created");
    create_symlink(ctx.root_path(), dangling.to_str().unwrap(), "dangling");
    let root = ctx.root_handle().await;
    let link = ctx.lookup_handle(root.clone(), "link").await;

    let target_before = stdfs::metadata(&target).unwrap();

    // Mode changes on a symlink are ignored, as in nfsd.
    expect_ok(
        set_attr::SetAttr::set_attr(
            &ctx.fs,
            set_attr::Args {
                file: link.clone(),
                new_attr: sized_attr(Some(MODE_RWX_MASK), None),
                guard: None,
            },
            &cred(),
        )
        .await,
        "set_attr mode on a symlink should be ignored",
    );
    // Timestamp changes apply to the symlink itself, not its target.
    expect_ok(
        set_attr::SetAttr::set_attr(
            &ctx.fs,
            set_attr::Args {
                file: link.clone(),
                new_attr: set_attr::NewAttr {
                    atime: set_attr::SetTime::ToClient(file::Time { seconds: 1_000_000, nanos: 0 }),
                    mtime: set_attr::SetTime::ToClient(file::Time { seconds: 1_000_000, nanos: 0 }),
                    ..default_new_attr()
                },
                guard: None,
            },
            &cred(),
        )
        .await,
        "set_attr times on a symlink should succeed without following it",
    );
    let fail = expect_err(
        set_attr::SetAttr::set_attr(
            &ctx.fs,
            set_attr::Args { file: link, new_attr: sized_attr(None, Some(0)), guard: None },
            &cred(),
        )
        .await,
        "set_attr size on a symlink should fail",
    );
    assert_eq!(fail.error, vfs::Error::InvalidArgument);

    // UNCHECKED create on an existing symlink must not open its target.
    expect_ok(
        create::Create::create(
            &ctx.fs,
            create::Args {
                object: dir_op(root.clone(), "link"),
                how: create::How::Unchecked(sized_attr(Some(0o666), None)),
            },
            &cred(),
        )
        .await,
        "unchecked create on a symlink should leave it alone",
    );
    let fail = expect_err(
        create::Create::create(
            &ctx.fs,
            create::Args {
                object: dir_op(root.clone(), "link"),
                how: create::How::Unchecked(sized_attr(None, Some(0))),
            },
            &cred(),
        )
        .await,
        "unchecked create truncating a symlink should fail",
    );
    assert_eq!(fail.error, vfs::Error::InvalidArgument);
    let link_meta = stdfs::symlink_metadata(ctx.root_path().join("link")).unwrap();
    assert!(link_meta.file_type().is_symlink());
    assert_eq!(link_meta.mtime(), 1_000_000);

    let target_meta = stdfs::metadata(&target).unwrap();
    assert_eq!(target_meta.permissions().mode() & MODE_FULL_MASK, 0o600);
    assert_eq!(target_meta.mtime(), target_before.mtime());
    assert_eq!(stdfs::read(&target).unwrap(), b"secret");

    // Nor create the target of a dangling one.
    expect_ok(
        create::Create::create(
            &ctx.fs,
            create::Args {
                object: dir_op(root, "dangling"),
                how: create::How::Unchecked(default_new_attr()),
            },
            &cred(),
        )
        .await,
        "unchecked create on a dangling symlink should leave it alone",
    );
    assert!(!dangling.exists());
}

#[tokio::test]
async fn symlink_creates_symbolic_link() {
    let ctx = TestContext::new();
    let root = ctx.root_handle().await;

    let success = expect_ok(
        symlink::Symlink::symlink(
            &ctx.fs,
            symlink::Args {
                object: dir_op(root, "link.txt"),
                attr: sized_attr(Some(0o700), None),
                path: file_path("target.txt"),
            },
            &cred(),
        )
        .await,
        "symlink should succeed",
    );
    assert!(success.file.is_some());
    assert!(matches!(success.attr.unwrap().file_type, file::Type::Symlink));
    assert_wcc_present(&success.wcc_data);
    assert_eq!(
        stdfs::read_link(ctx.root_path().join("link.txt")).unwrap(),
        PathBuf::from("target.txt")
    );
}

#[tokio::test]
async fn write_writes_data_with_offset_and_commit_matches_verifier() {
    let ctx = TestContext::new();
    write_file(ctx.root_path(), "file.txt", b"");
    let root = ctx.root_handle().await;
    let handle = ctx.lookup_handle(root, "file.txt").await;

    let write_result = expect_ok(
        write::Write::write(
            &ctx.fs,
            write::Args {
                file: handle.clone(),
                offset: 2,
                size: 3,
                stable: write::StableHow::DataSync,
                data: slice_from_bytes(b"xyz").await,
            },
            &cred(),
        )
        .await,
        "write should succeed",
    );
    assert_eq!(write_result.count, 3);
    assert_eq!(write_result.committed, write::StableHow::DataSync);
    assert_wcc_present(&write_result.file_wcc);
    assert_eq!(
        stdfs::read(ctx.root_path().join("file.txt")).unwrap(),
        vec![0, 0, b'x', b'y', b'z']
    );

    let commit_result = expect_ok(
        commit::Commit::commit(
            &ctx.fs,
            commit::Args { file: handle, offset: 0, count: 0 },
            &cred(),
        )
        .await,
        "commit after write should succeed",
    );
    assert_eq!(commit_result.verifier.0, write_result.verifier.0);
}

#[tokio::test]
async fn file_lifecycle_create_edit_read_and_remove() {
    let ctx = TestContext::new();
    let root = ctx.root_handle().await;

    let created = expect_ok(
        create::Create::create(
            &ctx.fs,
            create::Args {
                object: dir_op(root.clone(), "lifecycle.txt"),
                how: create::How::Guarded(default_new_attr()),
            },
            &cred(),
        )
        .await,
        "file create should succeed",
    );
    let handle = created.file.expect("create must return a file handle");

    let write_result = expect_ok(
        write::Write::write(
            &ctx.fs,
            write::Args {
                file: handle.clone(),
                offset: 0,
                size: 11,
                stable: write::StableHow::FileSync,
                data: slice_from_bytes(b"hello world").await,
            },
            &cred(),
        )
        .await,
        "file edit should succeed",
    );
    assert_eq!(write_result.count, 11);

    let read_result = expect_ok(
        read::Read::read(
            &ctx.fs,
            read::Args { file: handle.clone(), offset: 0, count: 11 },
            alloc_slice(11).await,
            &cred(),
        )
        .await,
        "file read should succeed",
    );
    assert_eq!(read_result.head.count, 11);
    assert!(read_result.head.eof);
    assert_eq!(slice_to_vec(&read_result.data), b"hello world");

    let removed = expect_ok(
        remove::Remove::remove(
            &ctx.fs,
            remove::Args { object: dir_op(root, "lifecycle.txt") },
            &cred(),
        )
        .await,
        "file delete should succeed",
    );
    assert_wcc_present(&removed.wcc_data);
    assert!(!ctx.root_path().join("lifecycle.txt").exists());

    let stale = expect_err(
        get_attr::GetAttr::get_attr(&ctx.fs, get_attr::Args { file: handle }, &cred()).await,
        "removed file handle should become stale",
    );
    assert_eq!(stale.error, vfs::Error::StaleFile);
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
    // on newly created regular files (Guarded and Unchecked) and FIFOs.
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
        stdfs::metadata(sgid_dir.join("guarded-exec")).unwrap().permissions().mode() & 0o7777,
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
        stdfs::metadata(sgid_dir.join("unchecked-noexec")).unwrap().permissions().mode() & 0o7777,
        0o0640
    );

    expect_ok(
        mk_node::MkNode::mk_node(
            &ctx.fs,
            mk_node::Args {
                object: dir_op(sgid_handle.clone(), "fifo"),
                what: mk_node::What::Fifo(sized_attr(Some(0o2750), None)),
            },
            &outsider,
        )
        .await,
        "mk_node in setgid dir should succeed",
    );
    assert_eq!(
        stdfs::symlink_metadata(sgid_dir.join("fifo")).unwrap().permissions().mode() & 0o7777,
        0o0750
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
        stdfs::metadata(sgid_dir.join("subdir")).unwrap().permissions().mode() & 0o7777,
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
        stdfs::metadata(sgid_dir.join("member-file")).unwrap().permissions().mode() & 0o7777,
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
        stdfs::metadata(sgid_dir.join("root-file")).unwrap().permissions().mode() & 0o7777,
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
        stdfs::metadata(plain_dir.join("plain-file")).unwrap().permissions().mode() & 0o7777,
        0o2755
    );
}
