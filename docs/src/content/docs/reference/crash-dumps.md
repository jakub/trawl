---
title: Crash dumps
description: Enable minidump capture for trawld on Debian or Helm, inspect dumps, and look up the variables, paths, and capabilities capture uses.
---

When `trawld` terminates on `SIGSEGV`, `SIGABRT`, or `SIGBUS`, it can write a minidump (`.dmp`) file containing the crashed process's threads, stacks, and nearby memory. Capture is disabled by default. See [What enabling crash dumps changes](#what-enabling-crash-dumps-changes) for the security trade-offs.

## Procedures

### Enable capture on Debian

1. Copy the packaged systemd drop-in into place and restart `trawld`:

   ```bash
   sudo install -D -m 0644 \
     /usr/share/doc/trawl-server/examples/crashdump.conf \
     /etc/systemd/system/trawld.service.d/crashdump.conf
   sudo systemctl daemon-reload && sudo systemctl restart trawld
   ```

   The drop-in grants `CAP_SYS_PTRACE` and configures the dump directory and retention limit:

   ```ini
   [Service]
   AmbientCapabilities=CAP_SYS_PTRACE
   Environment=TRAWL_CRASH_DUMP_DIR=/var/lib/trawl/cores
   Environment=TRAWL_CRASH_DUMP_RETAIN=10
   ```

2. Check the startup verdict in the journal:

   ```bash
   journalctl -u trawld | grep crash_dump
   ```

   Look for a line with `readiness="ready"`. See [Startup verdict](#startup-verdict) for other readiness states.

To write dumps to a custom location, update `TRAWL_CRASH_DUMP_DIR` in your copy of the drop-in and create that directory owned by `trawl` with mode `0700`. Do not replace `/var/lib/trawl/cores` with a symlink. On the next boot, `systemd-tmpfiles` replaces any non-directory at that path.

### Enable capture on Helm

1. Enable `crashDump.enabled` on the release. Set `TRAWL_IMAGE_TAG` to an image built from the same revision as your chart checkout, and pass that tag explicitly when enabling or disabling capture:

   ```bash
   helm upgrade --install "$TRAWL_RELEASE" ./chart/trawl --reuse-values \
     --set-string image.tag="${TRAWL_IMAGE_TAG:?Set the matching image tag}" \
     --set crashDump.enabled=true
   ```

2. Confirm both halves of the capability grant:

   ```bash
   kubectl exec -n "$TRAWL_NAMESPACE" "$TRAWL_POD" -c trawld -- getcap /usr/bin/trawld
   kubectl get pod -n "$TRAWL_NAMESPACE" "$TRAWL_POD" \
     -o jsonpath='{.spec.containers[?(@.name=="trawld")].securityContext}'
   ```

   The first command prints `/usr/bin/trawld cap_sys_ptrace=p`. The second lists `SYS_PTRACE` under `capabilities.add`.

3. Check the startup verdict in the `trawld` container log, or query it directly:

   ```bash
   trawl -p "$TRAWL_PROFILE" query 'service=trawld event_type=crash_dump last=24h | table _time, readiness, ptrace_scope, missing'
   ```

   The `readiness` column should show `ready`.

Keep `trawld` as the container's first process. Placing a wrapper binary in front of `trawld` drops the capability at exec time and causes the verdict to report `denied`. Because Kubernetes Pod Security `restricted` and `baseline` reject `SYS_PTRACE`, the namespace needs `privileged` enforcement, an exemption, or a custom policy allowing the capability. Capture works under the chart's default `RuntimeDefault` seccomp profile.

### Find the dumps

`trawld` writes dumps to `TRAWL_CRASH_DUMP_DIR` as `trawld-crash-<nanoseconds>.dmp`. On Debian, the default directory is `/var/lib/trawl/cores`. On Helm, it is the `cores` PVC mounted at `crashDump.mountPath`.

When the monitor writes a dump, it prints one summary line to stderr:

```text
trawl-crashdump: wrote minidump /var/lib/trawl/cores/trawld-crash-1757100000000000000.dmp threads=37 memory_regions=214
```

- `threads=0 memory_regions=0` means the kernel rejected `ptrace` attach and the file contains only a header.
- `threads=? memory_regions=? (header unreadable: ...)` indicates a filesystem or disk error.

`trawld` retains at most `TRAWL_CRASH_DUMP_RETAIN` dumps. At startup and after each dump, it deletes the oldest `*.dmp` files by modification time. Do not store unrelated `*.dmp` files in the dump directory.

### Read a dump

1. Verify that the dump contains data by checking for a nonzero `threads` count in the `wrote minidump` log line.
2. Copy the dump as the `trawl` user or `root` to a workstation you control. No other account, including `trawl-web`, can read the directory.
3. Open the file in a minidump reader.
4. If you ask for help, share the stack summary rather than the raw `.dmp` file.

To verify the capability seal without triggering a crash, inspect the running process masks:

```bash
systemctl show trawld -p AmbientCapabilities
grep -E 'CapEff|CapPrm|NoNewPrivs' "/proc/$(systemctl show trawld -p MainPID --value)/status"
```

Bit 19 (mask `0000000000080000`) is absent from `trawld`'s `CapEff` and `CapPrm`, and `NoNewPrivs` is `1`. That confirms the seal is active. The monitor process at the verdict's `monitor_pid` retains bit 19.

### Disable capture and delete dumps

1. Remove the capability grant and restart `trawld`. Running `daemon-reload` alone leaves the running `trawld` process with `CAP_SYS_PTRACE`.

   On Debian:

   ```bash
   sudo rm /etc/systemd/system/trawld.service.d/crashdump.conf
   sudo systemctl daemon-reload && sudo systemctl restart trawld
   ```

   On Helm:

   ```bash
   helm upgrade --install "$TRAWL_RELEASE" ./chart/trawl --reuse-values \
     --set-string image.tag="${TRAWL_IMAGE_TAG:?Set the matching image tag}" \
     --set crashDump.enabled=false
   ```

2. Delete existing dumps. Disabling capture does not remove old files, and `trawld` stops pruning them once capture is off:

   ```bash
   sudo find /var/lib/trawl/cores -maxdepth 1 -type f -name '*.dmp' -delete
   ```

   Use `find` rather than a shell glob. Your shell expands globs as your unprivileged user, which cannot list the `0700` directory.

Crash dumps are excluded from the [backup procedure](/operate/backup-restore/).

## Reference

### Environment variables

| Variable | Default | Effect |
| --- | --- | --- |
| `TRAWL_CRASH_DUMP_DIR` | unset | Directory for `.dmp` files. Unset disables capture. `trawld` creates a missing directory with mode `0700` and leaves existing directories unchanged. |
| `TRAWL_CRASH_DUMP_RETAIN` | `10` | Maximum number of `.dmp` files to keep. |

Crash dump capture is supported on Linux only.

### Files and paths

| Path | Channel | Role |
| --- | --- | --- |
| `/usr/share/doc/trawl-server/examples/crashdump.conf` | Debian | Packaged systemd drop-in. Inactive until copied. |
| `/etc/systemd/system/trawld.service.d/crashdump.conf` | Debian | Active systemd drop-in. |
| `/usr/lib/tmpfiles.d/trawl.conf` | Debian | Creates `/var/lib/trawl/cores` as `0700 trawl:trawl` on package configure and boot, replacing any non-directory at that path. |
| `/var/lib/trawl/cores` | Both | Default dump directory. |
| `/usr/bin/trawld` in the image | Helm | Includes the `cap_sys_ptrace=p` file capability. |
| `cores` PVC | Helm | Mounted at `crashDump.mountPath` in the `trawld` container only, separate from the data PVC. The chart rejects a `crashDump.mountPath` at, under, or above the query scratch directory. |

The Helm chart exposes `crashDump.enabled` (`false`), `crashDump.size` (`2Gi`), `crashDump.storageClass` (`""`), `crashDump.mountPath` (`/var/lib/trawl/cores`), and `crashDump.retain` (`10`). See the [chart README](https://github.com/jakub/trawl/blob/{{release.tag}}/chart/trawl/README.md) for the complete chart value list.

### Capabilities granted

| Channel | Grant | Effect |
| --- | --- | --- |
| Debian | `AmbientCapabilities=CAP_SYS_PTRACE` in the drop-in | Both `trawld` and the monitor start with `CAP_SYS_PTRACE`. `NoNewPrivileges=true` in `trawld.service` does not strip ambient capabilities. |
| Helm | `SYS_PTRACE` in the `trawld` container's `capabilities.add`, plus `cap_sys_ptrace=p` on `/usr/bin/trawld` | The container init process receives the bit, and the file capability propagates it across `trawld`'s exec of the monitor while keeping `allowPrivilegeEscalation: false`. Only the `trawld` container changes. |

After startup, only the monitor keeps `CAP_SYS_PTRACE` effective. `trawld` drops the capability from all of its own sets and enables `no_new_privs`.

### Monitor process lifecycle

| Step | What happens |
| --- | --- |
| Start | Before spawning any threads, `trawld` re-execs its own binary as the monitor. `PR_SET_PDEATHSIG` terminates the monitor if `trawld` exits. |
| Raise | The monitor logs `trawl-crashdump monitor: cap_sys_ptrace raise ok` or `... raise failed: <error>` to stderr, then binds an abstract Unix socket keyed to `trawld`'s PID. A failed raise does not stop the monitor. |
| Identity check | `trawld` verifies `SO_PEERCRED` on its socket connection. If the peer is not its own child running under the same UID, capture fails to arm with `reason="monitor_identity"`. |
| Crash | The signal handler prints `trawld: FATAL signal caught - writing minidump to crash-dump dir` to stderr, requests a dump from the monitor, waits for completion, and re-raises the signal. The process exits with the original signal (`status=11/SEGV` in systemd, `139` in a shell). |
| Dump | The monitor attaches to the PID reported by the kernel on the connection, never a client-supplied PID. It writes the `.dmp` file with mode `0600`, prints the `wrote minidump` line, and prunes older dumps to the retain limit. |
| Malformed client | Any local process in the same network namespace can connect to the abstract socket. An unparseable frame causes the monitor to exit. Because `trawld` does not respawn the monitor, a subsequent crash produces no dump. |

### Startup verdict

After initializing tracing, `trawld` logs one `crash_dump` event with these fields: `readiness`, `ptrace_scope`, `monitor_pid`, `monitor_cap_eff_ptrace`, `monitor_cap_prm_ptrace`, `monitor_no_new_privs`, `self_cap_eff_ptrace`, `self_cap_prm_ptrace`, `self_no_new_privs`, `dumpable`, `ptracer_set`, `dir`, `retain`, `missing`, and `reason`.

| `readiness` | Meaning | Handler installed |
| --- | --- | --- |
| `ready` | The capability, Yama scope, and exec rules allow `ptrace` attach. SELinux, AppArmor, and seccomp are not probed. | Yes |
| `denied` | A prerequisite is missing, so a crash writes a dump with zero threads. `missing="CAP_SYS_PTRACE"` identifies a missing capability. No `missing` field with `ptrace_scope=3` means the kernel blocks all tracers. | Yes |
| `indeterminate` | A probe input could not be read. Verify that `monitor_pid` is running and inspect its capability masks. | Yes |
| `failed` | Capture did not arm. `reason` is one of `current_exe`, `dump_dir`, `spawn_monitor`, `monitor_unreachable`, `monitor_identity`, or `attach_handler`. `trawld` continues running. | No |

If dropping capabilities fails during the startup seal, `trawld` never emits the `crash_dump` event. Instead, it prints a line starting with `[trawld] crash-dump seal failed` to stderr and exits with code `1`.

### Yama `ptrace_scope`

| `/proc/sys/kernel/yama/ptrace_scope` | Debian | Helm |
| --- | --- | --- |
| `0` | Works | Works |
| `1` | Works via `PR_SET_PTRACER` set to the monitor | Works via `PR_SET_PTRACER` set to the monitor |
| `2` | Works via `CAP_SYS_PTRACE` | Works via `CAP_SYS_PTRACE` |
| `3` | Blocked | Blocked |

Scope `3` blocks all `ptrace` attachment and has no workaround.

## What enabling crash dumps changes

Enabling crash dump capture grants `CAP_SYS_PTRACE` to the Trawl service. Because `CAP_SYS_PTRACE` bypasses kernel UID checks for `ptrace`, its holder can read and write the memory of any visible process, including root-owned services.

After startup, only the monitor keeps `CAP_SYS_PTRACE`, and `trawld` cannot regain it. That reduces exposure from ordinary bugs in the query path, but it is not a security boundary against a compromised `trawld` daemon. The monitor is `trawld`'s child running under the same UID and attaches on request, so treat the capability as granted to the entire service.

A minidump is a raw copy of process memory. The `0700` directory and `0600` file permissions are the only protection for API tokens, TLS private keys, and database passwords captured in a dump. On a dedicated log host, that trade-off is usually acceptable. On a shared host running other sensitive workloads, weigh that access before enabling capture.
