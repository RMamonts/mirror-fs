use std::io::ErrorKind;
use std::sync::Arc;

use clap::Parser;
use tokio::net::TcpListener;
use tracing::info;

use nfs_mamont::vfs::file;
use nfs_mamont::vfs::file::Path as VfsPath;
use nfs_mamont::{handle_forever, Allocator, Buffer, ServerContext};

use nfs_mamont_util::{MountService, NlmService, PoolAllocator};

pub mod args;
pub mod config;
pub mod fs;
pub mod fs_map;

pub mod auth;
#[cfg(test)]
mod tests;

/// Attaches one [`fs::MirrorFS`] backend per configured export and registers its root handle with `mount_service`.
async fn register_exports<A, B>(
    context: &ServerContext<A, fs::MirrorFS, B>,
    mount_service: &MountService,
    exports: &[config::ExportConfig],
    root_squash: bool,
) -> std::io::Result<Vec<file::Handle>>
where
    A: Allocator<Buffer = B> + Send + Sync + 'static,
    B: Buffer + 'static,
{
    let mut handles = Vec::with_capacity(exports.len());
    for export in exports {
        let fs = Arc::new(fs::MirrorFS::new(export.local_path.clone(), root_squash));
        let backend_id = context.add_backend(fs.clone()).ok_or_else(|| {
            std::io::Error::new(
                ErrorKind::Other,
                format!("no free backend slot for export {}", export.mount_path),
            )
        })?;
        fs.set_backend_id(backend_id).await;

        let root_handle = fs.root_handle().await;
        mount_service
            .add_export(VfsPath::new(export.mount_path.clone())?, root_handle.clone())
            .await;
        handles.push(root_handle);
    }
    Ok(handles)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("nfs_mamont=debug")),
        )
        .init();

    let args = args::Args::parse();

    let config = config::load_config(&args.config_path)?;
    let root_squash = !args.no_root_squash;

    let context = ServerContext::new(
        Arc::new(PoolAllocator::new(config.allocator.buffer_size, config.allocator.buffer_count)),
        config.vfs_pool_size,
    );

    info!(export_root = %config.export_root.display(), bind = %args.addr, "mirrorfs startup");

    let listener = TcpListener::bind(&args.addr).await?;

    let mount_service = Arc::new(MountService::new());
    register_exports(&context, &mount_service, &config.exports, root_squash).await?;

    let nlm_service = Arc::new(NlmService::new());
    handle_forever(listener, context, mount_service, nlm_service).await
}

#[cfg(test)]
mod main_tests {
    use std::num::NonZeroUsize;
    use std::sync::Arc;

    use nfs_mamont::auth::{AuthSysParams, Credential};
    use nfs_mamont::consts::nfsv3::NFS3_COOKIEVERFSIZE;
    use nfs_mamont::vfs::file;
    use nfs_mamont::vfs::{get_attr, lookup, read_dir, read_dir_plus};
    use nfs_mamont::ServerContext;
    use nfs_mamont_util::{MountService, PoolAllocator};

    use crate::config::{AllocatorConfig, ExportConfig};
    use crate::register_exports;

    #[tokio::test]
    async fn separate_exports_get_distinct_backends_fs_ids_and_isolated_dotdot() {
        let tempdir = tempfile::tempdir().unwrap();
        let export_a = tempdir.path().join("a");
        let export_b = tempdir.path().join("b");
        std::fs::create_dir_all(&export_a).unwrap();
        std::fs::create_dir_all(&export_b).unwrap();

        let alloc = AllocatorConfig::default();
        let context = ServerContext::new(
            Arc::new(PoolAllocator::new(alloc.buffer_size, alloc.buffer_count)),
            NonZeroUsize::new(2).unwrap(),
        );
        let mount_service = MountService::new();
        let exports = vec![
            ExportConfig { local_path: export_a, mount_path: "/a".to_owned() },
            ExportConfig { local_path: export_b, mount_path: "/b".to_owned() },
        ];

        let handles = register_exports(&context, &mount_service, &exports, false).await.unwrap();
        assert_eq!(handles.len(), 2);
        assert_ne!(handles[0].backend_id(), handles[1].backend_id());

        let cred = Credential::Sys(AuthSysParams {
            stamp: 0,
            machine_name: "test".to_owned(),
            uid: 0,
            gid: 0,
            gids: Vec::new(),
        });

        let fs_a = context.get_backend(handles[0].backend_id()).unwrap();
        let fs_b = context.get_backend(handles[1].backend_id()).unwrap();

        let attr_a = get_attr::GetAttr::get_attr(
            fs_a.as_ref(),
            get_attr::Args { file: handles[0].clone() },
            &cred,
        )
        .await
        .ok()
        .expect("get_attr on export a should succeed")
        .object;
        let attr_b = get_attr::GetAttr::get_attr(
            fs_b.as_ref(),
            get_attr::Args { file: handles[1].clone() },
            &cred,
        )
        .await
        .ok()
        .expect("get_attr on export b should succeed")
        .object;
        assert_ne!(attr_a.fs_id, attr_b.fs_id);

        // Lookup and readdirplus of `..` at each export root must stay on that export root,
        // rather than escaping into the shared parent `tempdir`.
        let dotdot = lookup::Lookup::lookup(
            fs_a.as_ref(),
            lookup::Args {
                parent: handles[0].clone(),
                name: file::Name::new("..".to_owned()).unwrap(),
            },
            &cred,
        )
        .await
        .ok()
        .expect("lookup '..' at export root should succeed");
        assert_eq!(dotdot.file, handles[0]);
        assert_eq!(dotdot.file_attr.unwrap().file_id, attr_a.file_id);

        let dir_entries = read_dir_plus::ReadDirPlus::read_dir_plus(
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
        .await
        .ok()
        .expect("read_dir_plus at export root should succeed")
        .entries;
        let dotdot_entry =
            dir_entries.into_iter().find(|entry| entry.file_name.as_str() == "..").unwrap();
        assert_eq!(dotdot_entry.file_handle.unwrap(), handles[0]);
        assert_eq!(dotdot_entry.file_id, attr_a.file_id);
    }
}
