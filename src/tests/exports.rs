use nfs_mamont::consts::nfsv3::NFS3_COOKIEVERFSIZE;
use nfs_mamont::vfs::{get_attr, lookup, read_dir, read_dir_plus};
use nfs_mamont::BackendRegistry;
use nfs_mamont_util::MountService;

use super::helpers::{cred, expect_ok, name};
use crate::config::ExportConfig;
use crate::register_exports;

#[tokio::test]
async fn separate_exports_get_distinct_backends_fs_ids_and_isolated_dotdot() {
    let tempdir = tempfile::tempdir().unwrap();
    let export_a = tempdir.path().join("a");
    let export_b = tempdir.path().join("b");
    std::fs::create_dir_all(&export_a).unwrap();
    std::fs::create_dir_all(&export_b).unwrap();
    std::fs::write(export_a.join("file.txt"), b"x").unwrap();

    let backends = BackendRegistry::new();
    let mount_service = MountService::new();
    let exports = vec![
        ExportConfig { local_path: export_a, mount_path: "/a".to_owned() },
        ExportConfig { local_path: export_b, mount_path: "/b".to_owned() },
    ];

    let handles = register_exports(&backends, &mount_service, &exports, false).await.unwrap();
    assert_eq!(handles.len(), 2);
    assert_ne!(handles[0].backend_id(), handles[1].backend_id());

    let cred = cred();
    let fs_a = backends.get(handles[0].backend_id()).unwrap();
    let fs_b = backends.get(handles[1].backend_id()).unwrap();

    let attr_a = expect_ok(
        get_attr::GetAttr::get_attr(
            fs_a.as_ref(),
            get_attr::Args { file: handles[0].clone() },
            &cred,
        )
        .await,
        "get_attr on export a should succeed",
    )
    .object;
    let attr_b = expect_ok(
        get_attr::GetAttr::get_attr(
            fs_b.as_ref(),
            get_attr::Args { file: handles[1].clone() },
            &cred,
        )
        .await,
        "get_attr on export b should succeed",
    )
    .object;
    assert_ne!(attr_a.fs_id, attr_b.fs_id);

    let file_a = expect_ok(
        lookup::Lookup::lookup(
            fs_a.as_ref(),
            lookup::Args { parent: handles[0].clone(), name: name("file.txt") },
            &cred,
        )
        .await,
        "lookup file.txt on export a should succeed",
    )
    .file;
    let attr_file_a = expect_ok(
        get_attr::GetAttr::get_attr(fs_a.as_ref(), get_attr::Args { file: file_a }, &cred).await,
        "get_attr file.txt on export a should succeed",
    )
    .object;
    assert_eq!(attr_a.fs_id, attr_file_a.fs_id);

    // Lookup and readdirplus of `..` at each export root must stay on that export root,
    // rather than escaping into the shared parent `tempdir`.
    let dotdot = expect_ok(
        lookup::Lookup::lookup(
            fs_a.as_ref(),
            lookup::Args { parent: handles[0].clone(), name: name("..") },
            &cred,
        )
        .await,
        "lookup '..' at export root should succeed",
    );
    assert_eq!(dotdot.file, handles[0]);
    assert_eq!(dotdot.file_attr.unwrap().file_id, attr_a.file_id);

    let dir_entries = expect_ok(
        read_dir_plus::ReadDirPlus::read_dir_plus(
            fs_a.as_ref(),
            read_dir_plus::Args {
                dir: handles[0].clone(),
                cookie: read_dir::Cookie::new(0),
                cookie_verifier: read_dir::CookieVerifier::new([0u8; NFS3_COOKIEVERFSIZE]),
                dir_count: 4096,
                max_count: 4096,
            },
            &cred,
        )
        .await,
        "read_dir_plus at export root should succeed",
    )
    .entries;

    let dotdot_entry = dir_entries
        .into_iter()
        .find(|entry| entry.file_name.as_str() == "..")
        .expect("missing '..' entry");
    assert_eq!(dotdot_entry.file_handle.unwrap(), handles[0]);
    assert_eq!(dotdot_entry.file_id, attr_a.file_id);
}
