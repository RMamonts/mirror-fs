use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, file, read_link};

use super::{MirrorFS, MirrorInner, OpError};

impl read_link::ReadLink for MirrorFS {
    async fn read_link(
        &self,
        args: read_link::Args,
        _cred: &Credential,
    ) -> Result<read_link::Success, read_link::Fail> {
        self.run_blocking(move |inner| inner.read_link_sync(args)).await
    }
}

impl MirrorInner {
    fn read_link_sync(&self, args: read_link::Args) -> Result<read_link::Success, read_link::Fail> {
        let resolved = self
            .resolve(&args.file)
            .map_err(|error| read_link::Fail { error, symlink_attr: None })?;

        let do_read_link = || -> Result<read_link::Success, OpError> {
            if !matches!(resolved.attr.file_type, file::Type::Symlink) {
                return Err(vfs::Error::InvalidArgument.into());
            }
            let target = std::fs::read_link(&resolved.path)?;
            let target_str = target.to_str().ok_or(vfs::Error::IO)?.to_owned();
            let data = file::Path::new(target_str).map_err(|_| vfs::Error::InvalidArgument)?;
            Ok(read_link::Success { symlink_attr: Some(resolved.attr.clone()), data })
        };

        do_read_link()
            .map_err(|OpError(error)| read_link::Fail { error, symlink_attr: Some(resolved.attr) })
    }
}
