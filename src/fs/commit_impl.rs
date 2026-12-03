use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::commit;

use crate::auth;

use super::{MirrorFS, MirrorInner, OpError, EMPTY_WCC};

impl commit::Commit for MirrorFS {
    async fn commit(
        &self,
        args: commit::Args,
        cred: &Credential,
    ) -> Result<commit::Success, commit::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.commit_sync(args, &creds)).await
    }
}

impl MirrorInner {
    fn commit_sync(
        &self,
        args: commit::Args,
        creds: &auth::Credentials,
    ) -> Result<commit::Success, commit::Fail> {
        let resolved = match self.resolve_write(creds, &args.file) {
            Ok(resolved) => resolved,
            Err(OpError(error)) => return Err(commit::Fail { error, file_wcc: EMPTY_WCC }),
        };
        let before = resolved.wcc_before();

        let do_commit = || -> Result<commit::Success, OpError> {
            Self::validate_regular(&resolved.attr)?;
            let file = Self::open_regular(&resolved.path, std::fs::OpenOptions::new().write(true))?;
            file.sync_all()?;
            Ok(commit::Success {
                file_wcc: self.wcc_data(&resolved.path, before),
                verifier: self.write_verifier(),
            })
        };

        do_commit().map_err(|OpError(error)| commit::Fail {
            error,
            file_wcc: self.wcc_data(&resolved.path, before),
        })
    }
}
