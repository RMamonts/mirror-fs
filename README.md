# mirror-fs

A user-space NFS server written in Rust that _mirrors_ local directories to
NFS clients. Files created, modified, or removed through the server appear in
the host filesystem, and any local edits are immediately visible to clients ---
the exported tree is the real filesystem, not a copy.

## Status

Work-in-progress. Current release: **NFSv3 over TCP** with the **MOUNT**
service.

## Requirements

- Rust **1.75** or newer (edition 2021)
- A Unix-like OS (uses `libc` and Unix filesystem metadata APIs)
- Client mount support for NFSv3 (any modern kernel)

## Building

```sh
cargo build --release
```

The server binary is `target/release/mirrorfs`. The only external dependency
is `nfs-mamont`, fetched from GitHub at a pinned revision.

## Testing

Unit tests need neither privileges nor an NFS mount:

```sh
cargo test
```

The conformance suites run a real NFS client against a temporary export.
They need `sudo`, `mount.nfs`, and the test submodules:

```sh
git submodule update --init
```

Each suite has a one-time `*-build.sh` for its dependencies and a runner. The
runner starts `mirror-fs` as root on `127.0.0.1:20490`, exports a fresh
directory under `/tmp/<suite>`, mounts it, runs the suite, then unmounts and
stops the server. Set `MIRROR_FS_BIN` to reuse a prebuilt binary and
`NFS_TESTS_PORT` to change the port.

Results are compared with `nfs-tests/<suite>-known-failures.txt`. A run fails
both when a new failure appears and when a listed failure starts passing, so
pass `--update` to rewrite the file from the current run. Trailing arguments
select individual tests; the exact filters differ per suite.

To update a known-failures file from a report you already have, such as a CI
log, feed it to `nfs-tests/update-known.py` instead. The file is taken from the
report's headers, and `-k <file>` overrides that:

```sh
nfs-tests/update-known.py ci.log
nfs-tests/xfstests.sh | tee /dev/stderr | nfs-tests/update-known.py
```

Suites:

- [pjdfstest](https://github.com/pjd/pjdfstest), POSIX syscall conformance.
  Build needs `autoconf` and `automake`.

  ```sh
  nfs-tests/pjdfstest-build.sh
  nfs-tests/pjdfstest.sh [--update] [chmod rename/09.t ...]
  ```

- [cthon04](https://github.com/linux-nfs/cthon04), Connectathon NFS tests.
  Build needs `libtirpc` and `pkg-config`; the general suite needs `groff`.
  Lock tests (skipped by default) use NLM, so `rpcbind` and `rpc.statd` must be running.

  ```sh
  nfs-tests/cthon-build.sh
  nfs-tests/cthon.sh [--update] [basic special/holey ...]
  ```

- [xfstests](https://git.kernel.org/pub/scm/fs/xfs/xfstests-dev.git), the kernel's
  file system regression suite. It serves separate test and scratch exports, and
  extra arguments go to `check` (default `-g quick`). Dependencies are listed
  in the "Ubuntu or Debian" section of [nfs-tests/xfstests/README](nfs-tests/xfstests/README).

  ```sh
  nfs-tests/xfstests.sh [--update] [-g quick | generic/001 ...]
  ```

## Usage

```
mirrorfs [OPTIONS] -c <CONFIG>

Options:
  -c, --config <CONFIG>  Path to TOML configuration file [required]
  -a, --addr <ADDR>      IP address and TCP port to listen on [default: 0.0.0.0:2049]
  -h, --help             Print help
```

Example:

```sh
mirrorfs -c config.toml
```

## Configuration

The server is configured with a single TOML file:

```toml
[allocator]
buffer_size  = 1048576    # bytes per pooled RPC buffer
buffer_count = 2048       # number of buffers in the pool

vfs_pool_size = 10        # VFS task pool size (perf tunable)

[exports]
root  = "/tmp/nfs"        # base directory that gets mirrored
paths = ["fs01", "fs02"]  # relative directories under `root` to export
```

## Mounting from a client

```sh
# On the NFS server
mirrorfs -c config.toml

# On the client
mkdir -p /mnt/fs01
mount -t nfs -o tcp,vers=3 <server-address>:/fs01 /mnt/fs01
```

The server listens on TCP port 2049 by default (`-a` to change it) and handles
client connections concurrently. Only TCP is supported (no UDP).

## Roadmap

- NFSv3 (and NFSv4.* in future) on top of `nfs-mamont`

## Contributing

Contributions are welcome! Check the issues in the TODO column on our
[Kanban](https://github.com/orgs/RMamonts/projects/9)

## License

MIT — see the [LICENSE](LICENSE) file.
