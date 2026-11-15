# Application integration — 2026-10-28

This records the initial integration snapshot. The subsequent feedback-controller
revision, current test counts, live checks and release fingerprint are recorded
in [ADAPTIVE_FEEDBACK.md](ADAPTIVE_FEEDBACK.md).

The user requested enabling this crate throughout the application's SFTP file
transfers after the initial experiments. `xsftp-core` now depends on
`xsftp-sftp`, with no direct `russh-sftp` dependency or legacy transfer path.
The upstream protocol implementation remains an internal dependency of this
crate. The upstream high-level writer is retained only as an explicit benchmark
baseline in `examples/upload_bench.rs`.

## Shared mechanism

Readers and writers use the same controller: 16 initial requests, bounded to
4–128 requests. Framed data packets are at most 64 KiB by default, subject to
server limits, and each reader/writer has an 8 MiB buffering-span budget.
Uploads coalesce small input chunks; downloads reorder replies and retry short
reads. Individual request tasks measure completion latency while a relay is
busy with its other endpoint.

The application routes these operations through the crate:

- Local uploads and downloads, including clipboard imports and file drops.
- Two-server streaming relays, with adaptive reading and writing on both sides.
- Disk-cache transfers involving FTP, with an adaptive SFTP endpoint.
- Directory transfer child tasks, empty files, and resume checkpoints.
- Opening remote files, editor reads, and editor saves/overwrites.
- Partial reads/writes, truncation, and file/directory metadata operations.
- Same-server copies, using adaptive streaming; moves first try SFTP RENAME and
  fall back to adaptive copying if the rename fails.

Cancellation drops unfinished handles, immediately retires their SFTP channel,
and prevents returning it to the idle pool. Resume uses the contiguous confirmed
offset and truncates any uncertain tail. WRITE acceptance does not imply fsync.
Source-size checks cannot detect external changes that preserve file size.

## Automated validation

`cargo test --workspace --locked --quiet` passed **281 tests**, with three
existing ignored tests. The SFTP crate contributes 16 upload regression tests
and 13 streaming/client tests. Five application adapter tests cover the actual
relay, growing disk cache, resume with an uncertain tail, dropped sink/pool
exclusion, and direct file/metadata operations.

The protocol tests cover delayed/out-of-order replies, bounded buffers, read
shortfalls and source truncation, upload failures/timeouts, cancellation,
independent acknowledgement progress, packet coalescing, reconnect/resume, and
adaptive growth/backoff. The application tests exchange real SFTP packets with
the controlled peer rather than replacing the new client with a mock trait.

`cargo clippy -p xsftp-sftp --all-targets --locked -- -D warnings` also passed.

## Live application check

`cargo run -p xsftp-core --example sftp_integration --locked --
HOST=SHA256:... HOST=SHA256:... HOST=SHA256:...` exercised the application's
public Core API and real database-backed task queue. The three user-provided
servers were 10.168.124.97, 10.168.124.99, and 10.168.124.100, with pinned host
keys. Credentials were encrypted in a temporary application directory and
were not added to the user's desktop keyring or these records.

All six groups passed:

1. Local import/upload and open/download on server 97.
2. Server 97 → 99 relay and byte-for-byte download verification.
3. Server 99 → 100 relay and byte-for-byte download verification.
4. Same-server copy, rename-based move, source removal, and content checks.
5. Empty-file creation, Unicode editor save/read, range read/write, rename/list.
6. Recursive directory tasks, a nested file, an empty directory, and an empty file.

The payload was 131,091 bytes. Content checks compared downloaded bytes with
their original input. The full check took 87.36 seconds, including connections,
task scheduling, validation, and cleanup. All three private remote scratch trees
were removed successfully. The raw pass records are in
[`experiments/2026-10-28/application-integration.json`](experiments/2026-10-28/application-integration.json).

These small live transfers validate application integration and correctness.
They do not establish adaptive convergence or a reliable throughput improvement.
The historical performance evidence and its limitations remain in
[EXPERIMENTS.md](EXPERIMENTS.md).

## Windows release

`./build-win.sh -p xsftp-sftp` succeeded after integration. The resulting
`target/x86_64-pc-windows-msvc/release/xsftp.exe` is an x86-64 Windows GUI
executable, includes icon and icon-group resources, and has no dynamic
VCRUNTIME/MSVCP/UCRTBASE imports. It was cross-compiled and inspected on Linux;
interactive Windows UI testing was not performed.

SHA-256: `fbf112af9d0ba70b0773fa9bbf17c6b773a61a3292047099ed6ffac9ad757bcf`.
