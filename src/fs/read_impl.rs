use std::io::{Read, Seek, SeekFrom};

use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::read;
use nfs_mamont::Buffer;

use crate::auth;

use super::{MirrorFS, MirrorInner, OpError};

impl<B: 'static + Buffer> read::Read<B> for MirrorFS {
    async fn read(
        &self,
        args: read::Args,
        data: B,
        cred: &Credential,
    ) -> Result<read::Success<B>, read::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.read_sync(args, data, &creds)).await
    }
}

impl MirrorInner {
    fn read_sync<B: Buffer>(
        &self,
        args: read::Args,
        mut data: B,
        creds: &auth::Credentials,
    ) -> Result<read::Success<B>, read::Fail> {
        let resolved = match self.resolve_read(creds, &args.file) {
            Ok(resolved) => resolved,
            Err(OpError(error)) => return Err(read::Fail { error, file_attr: None }),
        };

        let do_read = || -> Result<read::Success<B>, OpError> {
            Self::validate_regular(&resolved.attr)?;

            let mut file =
                Self::open_regular(&resolved.path, std::fs::OpenOptions::new().read(true))?;

            let file_len = resolved.meta.len();
            let start = args.offset.min(file_len);
            let end = args.offset.saturating_add(args.count as u64).min(file_len);
            let requested = end.saturating_sub(start) as usize;
            let mut remaining = requested;
            let mut read_count = 0usize;
            file.seek(SeekFrom::Start(start))?;
            if remaining > 0 {
                for chunk in data.chunks_mut() {
                    if remaining == 0 {
                        break;
                    }

                    let to_read = chunk.len().min(remaining);
                    let mut chunk_offset = 0usize;

                    while chunk_offset < to_read {
                        match file.read(&mut chunk[chunk_offset..to_read]) {
                            Ok(0) => {
                                remaining = 0;
                                break;
                            }
                            Ok(bytes) => {
                                chunk_offset += bytes;
                                read_count += bytes;
                            }
                            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(error) => return Err(error.into()),
                        }
                    }

                    if chunk_offset < to_read {
                        break;
                    }

                    remaining -= to_read;
                }
            }

            Ok(read::Success {
                head: read::SuccessHeader {
                    file_attr: Some(resolved.attr.clone()),
                    count: read_count as u32,
                    eof: start.saturating_add(read_count as u64) >= file_len,
                },
                data,
            })
        };

        do_read().map_err(|OpError(error)| read::Fail { error, file_attr: Some(resolved.attr) })
    }
}
