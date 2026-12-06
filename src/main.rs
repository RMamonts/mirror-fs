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
