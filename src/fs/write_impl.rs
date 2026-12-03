use std::io::{IoSlice, Seek, SeekFrom, Write};

use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::write;
use nfs_mamont::Buffer;

use crate::auth;

use super::{MirrorFS, MirrorInner, OpError, EMPTY_WCC};

impl<B: 'static + Buffer> write::Write<B> for MirrorFS {
    async fn write(
        &self,
        args: write::Args<B>,
        cred: &Credential,
    ) -> Result<write::Success, write::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.write_sync(args, &creds)).await
    }
}

impl MirrorInner {
    fn write_sync<B: Buffer>(
        &self,
        args: write::Args<B>,
        creds: &auth::Credentials,
    ) -> Result<write::Success, write::Fail> {
        let resolved = match self.resolve_write(creds, &args.file) {
            Ok(resolved) => resolved,
            Err(OpError(error)) => return Err(write::Fail { error, wcc_data: EMPTY_WCC }),
        };
        let before = resolved.wcc_before();

        let do_write = || -> Result<write::Success, OpError> {
            Self::validate_regular(&resolved.attr)?;

            let mut file =
                Self::open_regular(&resolved.path, std::fs::OpenOptions::new().write(true))?;

            let mut remaining = args.size as usize;
            let data: Vec<IoSlice<'_>> = args
                .data
                .chunks()
                .filter_map(|chunk| {
                    if remaining == 0 {
                        return None;
                    }
                    let take = chunk.len().min(remaining);
                    remaining -= take;
                    Some(IoSlice::new(&chunk[..take]))
                })
                .collect();
            file.seek(SeekFrom::Start(args.offset))?;

            let size = loop {
                match file.write_vectored(&data) {
                    Ok(n) => break n as u32,
                    Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error.into()),
                }
            };

            self.kill_suid(&resolved.path, &resolved.attr, creds)?;

            match args.stable {
                write::StableHow::Unstable => {}
                write::StableHow::DataSync => file.sync_data()?,
                write::StableHow::FileSync => file.sync_all()?,
            }

            Ok(write::Success {
                file_wcc: self.wcc_data(&resolved.path, before),
                count: size,
                committed: args.stable,
                verifier: self.write_verifier(),
            })
        };

        do_write().map_err(|OpError(error)| write::Fail {
            error,
            wcc_data: self.wcc_data(&resolved.path, before),
        })
    }
}
