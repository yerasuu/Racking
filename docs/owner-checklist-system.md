# Owner checklist: the system install on a declared machine

Task #114 (decisions #101 and #103). The automated tests install, verify and uninstall `rack install --system` on a staged root with fake `useradd`, `visudo` and `systemctl`, and play root with `RACK_TEST_ROOT_UID` (`docs/layout.md`, "Tests and `RACK_TEST_ROOT`"). They cannot check real root ownership, a real `visudo`, real `sudo`, real systemd, a real worker account or a real `claude` login. This checklist covers what they leave out. The owner works through it by hand, from a terminal of their own with `sudo`, on a declared test machine. The first such machine is `rtx`, a CachyOS x86_64 test machine on the LAN.

Background: [install modes](install-modes.md), [`rack help install`](commands/install.md), [layout](layout.md), [SECURITY.md](../SECURITY.md).

How to read each step:

- **Run**: the command, ready to copy and paste. `OWNER` stands for your login on rtx, `SERVER` for the Racking server's `host:port` (for example `192.168.1.50:7878`), and `JOB` for a job id such as `j42`.
- **Expect**: the output and the exit code (`echo "exit $?"` follows every command whose exit code matters). Lines in quotes come from the code at commit `b9bf1e0`. A `...` stands for text that changes from run to run (hashes, times, pids).
- **On mismatch**: what to do. Unless the step says otherwise: stop, copy the full output to the results (section 11), mark the step `FAIL`, and go to the next section only if the step says you can.

Every `rack` error goes to stderr as `rack: MESSAGE`. Exit code 2 is a usage error or one of `--system`'s refusals, 1 is a failure (or drift found by `--verify`), and 0 is success.

Run every command from your own terminal: a local console or your own SSH session. Never run them from a Claude Code session, except the one step in section 8 that tests this on purpose.

---

## 0. Prerequisites

### 0.1 A disposable machine, with a snapshot

rtx must be a machine you can throw away. Under `--sudo full` (section 7) the worker is root.

- **Run**: take a snapshot you can roll back to: a VM snapshot, or on btrfs with snapper `sudo snapper create --description "before rack system install"`, then `sudo snapper list`.
- **Expect**: the snapshot shows in the list (or in the hypervisor).
- **On mismatch**: do not start. Without a way back, sections 7 and 10 are not safe to run.

### 0.2 None of your secrets on rtx

- **Run**: `ls -la ~/.ssh ~/.gnupg ~/.aws ~/.config/gh ~/.git-credentials ~/.netrc 2>&1 | head -40`
- **Expect**: nothing personal: no private keys you use elsewhere, no cloud or GitHub credentials. "No such file or directory" is fine.
- **On mismatch**: remove them, or use another machine. Section 6 puts one credential on rtx on purpose: the `claude` login of the worker. Section 10 removes it.

### 0.3 LAN only

- **Run**: `ip -4 addr show scope global` and `ip route`
- **Expect**: a private address (10/8, 172.16/12, 192.168/16). No port of rtx is forwarded by the router. The Racking server is reachable on the LAN (`curl -s http://SERVER/ | head -3` prints something). Section 6 also needs outbound internet for `claude`, and nothing else does.
- **On mismatch**: fix the network first ([setup-lan.md](setup-lan.md)).

### 0.4 sudo reads `/etc/sudoers.d`

The installer writes `/etc/sudoers.d/50-rack-worker`. It does not check that `sudo` reads that directory.

- **Run**: `sudo grep -nE '^[@#]includedir' /etc/sudoers`
- **Expect**: a line `@includedir /etc/sudoers.d` (or the older `#includedir /etc/sudoers.d`, which is not a comment).
- **On mismatch**: the drop-in will be ignored, and every `sudo` test below will fail for the wrong reason. Add the line with `sudo visudo` before you go on, and note this in the results.

### 0.5 sudo finds `/usr/local/bin`

After the install, `sudo rack ...` must run `/usr/local/bin/rack`.

- **Run**: `sudo grep -n secure_path /etc/sudoers`
- **Expect**: `secure_path` includes `/usr/local/bin` (CachyOS and Arch default: `/usr/local/sbin:/usr/local/bin:/usr/bin`).
- **On mismatch**: from section 3 on, write `sudo /usr/local/bin/rack` wherever this checklist says `sudo rack`.

### 0.6 No user-level rack on rtx for the same agent

- **Run**: `systemctl --user is-active rack-daemon.service; echo "exit $?"` and `ls ~/.config/rack 2>&1`
- **Expect**: `inactive` (or the unit not found) with a non-zero exit code, and preferably no `~/.config/rack`. The installer refuses while your own `rack daemon` serves the same agent as `/etc/rack/rack.conf`.
- **On mismatch**: `systemctl --user stop rack-daemon.service`, and keep it stopped for the whole run.

### 0.7 Build the binaries and compare their sha256

On your development machine, in the racking checkout, with a clean tree:

- **Run**:

  ```sh
  git status --short            # must print nothing
  git rev-parse --short HEAD    # write it in the results
  scripts/build.sh --no-windows --no-bundle
  ```

- **Expect**: `scripts/build.sh` ends with `dist/ ready:`, the `dist/SHA256SUMS` lines (`HASH  ./linux/rack`, `./linux/racking-mcp`, `./linux/racking-server`) and `built from HASH`, with no `(tracked files have uncommitted changes ...)`. Exit code 0. The build needs `cargo-zigbuild` and `zig` ([building-windows.md](building-windows.md)).
- **On mismatch**: fix the build. Never install a build from a dirty tree.

Copy the binaries to rtx with the same layout:

- **Run** (on the development machine):

  ```sh
  ssh OWNER@rtx 'mkdir -p rack-dist && chmod 755 rack-dist'
  scp -r dist/linux dist/SHA256SUMS OWNER@rtx:rack-dist/
  ```

- **Run** (on rtx):

  ```sh
  cd ~/rack-dist
  grep -E '\./linux/(rack|racking-mcp)$' SHA256SUMS | sha256sum -c -; echo "exit $?"
  stat -c '%U %a %n' . linux linux/rack linux/racking-mcp
  ./linux/rack --version
  ```

- **Expect**: `./linux/rack: OK` and `./linux/racking-mcp: OK`, exit 0. `stat` shows `OWNER` as the owner of all four, and no group or other write bit (755 for the directories and programs). `--version` prints the version you built (0.2.2 at the time of writing).
- **On mismatch**: a failed checksum means the copy is not the build: copy it again. A group- or world-writable file or directory makes the installer refuse ("root will not install it"): `chmod go-w` it.

### 0.8 Declare rtx in `/etc/rack/environments.toml`

You write this file by hand, as root. Neither `rack` nor any worker ever writes it. It is required only for `--sudo full` (section 7). Writing it now lets section 1 check its owner and mode too.

- **Run**:

  ```sh
  cat /proc/sys/kernel/hostname   # the name rack compares (not /etc/hostname)
  cat /etc/machine-id             # 32 lowercase hex digits
  sudo install -d -o root -g root -m 755 /etc/rack
  printf '[[environment]]\nname = "rtx"\nhostname = "%s"\nmachine_id = "%s"\npurpose = "disposable CachyOS test bench on the LAN"\n' \
    "$(cat /proc/sys/kernel/hostname)" "$(cat /etc/machine-id)" | sudo tee /etc/rack/environments.toml >/dev/null
  sudo chown root:root /etc/rack/environments.toml && sudo chmod 0644 /etc/rack/environments.toml
  sudo stat -c '%U:%G %a %F %n' /etc/rack /etc/rack/environments.toml
  sudo cat /etc/rack/environments.toml
  ```

- **Expect**: `root:root 755 directory /etc/rack` and `root:root 644 regular file /etc/rack/environments.toml`. The file shows the real hostname and machine id.
- **On mismatch**: fix the owner or mode. Each directory above the file, up to `/`, must be root's and not writable by group or others.

The owner decided that rtx gets no expiry by default (#101). An entry may also carry an expiry date: an unquoted TOML date with no time, good through that whole day (UTC). For example, as the line after `purpose`:

```toml
expires = 2027-06-30
```

Section 7.5 adds such a line on purpose, and then removes it.

Results: record the hostname, the machine id, the commit, the version and both sha256 values in section 11.

---

## 1. Dry run

The binaries are not installed yet, so run the copy in `~/rack-dist/linux` through `sudo ./rack`.

- **Run**:

  ```sh
  cd ~/rack-dist/linux
  sudo ./rack install --system --sudo actions --dry-run; echo "exit $?"
  ```

- **Expect**, exit 0, one line per step, in this order (`would:` means it would change this, `ok:` means it is already right, `todo:` is a note for you):

  ```text
  would: run groupadd --system rack
  would: run useradd --system --gid rack --home-dir /var/lib/rack/home --no-create-home --shell /usr/sbin/nologin --comment Racking worker rack-worker
  ok: run usermod --gid rack rack-worker
  ok: create directory /etc/rack (root:root, mode 755)
  would: create directory /var/lib/rack (rack-worker:rack, mode 750)
  would: create directory /var/lib/rack/home (rack-worker:rack, mode 700)
  would: install /usr/local/bin/rack from /home/OWNER/rack-dist/linux/rack, sha256 ... (root:root, mode 755)
  would: install /usr/local/bin/racking-mcp from /home/OWNER/rack-dist/linux/racking-mcp, sha256 ... (root:root, mode 755)
  ok: set /etc/rack/policy.toml to root:rack, mode 640, if it exists
  ok: set /etc/rack/rack.conf to root:rack, mode 640, if it exists
  ok: set /etc/rack/mode.json to root:root, mode 644, if it exists
  ok: set /etc/rack/environments.toml to root:root, mode 644, if it exists
  would: write /etc/rack/worker-settings.json (root:root, mode 644)
  would: write /etc/systemd/system/rack-daemon.service (root:root, mode 644)
  would: run systemctl daemon-reload
  would: run systemctl enable rack-daemon.service
  would: write /etc/sudoers.d/50-rack-worker (root:root, mode 440) once visudo -cf accepts it
  would: write /etc/rack/install.toml (root:root, mode 644) last: from now on this machine is a system install
  todo: give the worker its agent: sudo rack join CODE --server URL --config-dir /etc/rack, then sudo rack install --system again to set rack.conf's owner
  todo: no /etc/rack/policy.toml: the worker gets no root action until you write one (sudo rack policy init) and run sudo rack install --system again
  todo: start the daemon when rack.conf is in place: sudo systemctl start rack-daemon.service
  N to change or changed, M already as wanted
  the sudoers file it would install:
    | # rack install --system: the sudoers drop-in of the worker rack-worker (decision #101).
    | # Regenerate it with `sudo rack install --system`, remove it with `--uninstall`; never edit it by hand.
    | # grant: actions: only the root actions of /etc/rack/policy.toml, one exact argv per line
    | # (rack root list). After changing them, run `sudo rack install --system` again.
  ```

  The `usermod` line says `ok:` because the user does not exist yet: `useradd` already sets the group. `--shell` is the first of `/usr/sbin/nologin`, `/sbin/nologin` and `/usr/bin/nologin` that exists.

- **Check by hand**: both sha256 values in the plan equal the ones in `SHA256SUMS` (0.7). The sudoers text has no line that does not start with `#`, since there is no policy yet. Then run `sudo ls -ld /var/lib/rack /usr/local/bin/rack 2>&1; getent passwd rack-worker; echo "exit $?"`: the dry run changed nothing, so both paths are missing and `getent` exits 2.
- **On mismatch**: a refusal (exit 2) names its reason: fix it (0.6 or 0.7) and run again. A sha256 different from the build means you are not installing the build: stop. Any change on disk after a dry run is a bug: record it and stop.

---

## 2. Install with `actions`

- **Run**:

  ```sh
  cd ~/rack-dist/linux
  sudo ./rack install --system --sudo actions; echo "exit $?"
  ```

- **Expect**: the same lines as the dry run, with `done:` instead of `would:`. The `todo:` notes are unchanged, the summary line follows, and the exit code is 0. No `the sudoers file it would install:` block.
- **On mismatch**:
  - `rack: visudo -cf refused the sudoers file for /etc/sudoers.d/50-rack-worker, so nothing was installed: ...`, exit 1: copy the `visudo` text. `/etc/rack/install.toml` must not exist (`ls /etc/rack/install.toml` fails). Stop.
  - Any other failure, exit 1: copy it. If the message says `removed /etc/sudoers.d/50-rack-worker, written by this run, so the cut-short install grants nothing`, check that the file is gone. If it says `could not remove ... remove it yourself`, run `sudo rm /etc/sudoers.d/50-rack-worker` now. Stop.

Run it a second time to check that it is idempotent:

- **Run**: `sudo rack install --system --sudo actions; echo "exit $?"` (from now on `rack` is `/usr/local/bin/rack`)
- **Expect**: every step `ok:` except `done: run systemctl daemon-reload` and `done: run systemctl enable rack-daemon.service`, which run every time. Plus the three `todo:` notes. Exit 0.
- **On mismatch**: any other `done:` means a step does not see its own work: record the line.

---

## 3. Verify

### 3.1 `--verify`

- **Run**: `sudo rack install --system --verify; echo "exit $?"`
- **Expect**: ``ok: the system install is as `sudo rack install --system` makes it``, exit 0.
- **On mismatch**: copy every `drift:` line and the closing ``rack: N difference(s) from the system install; run `sudo rack install --system` to repair it`` (exit 1). Do not repair before you record it.

### 3.2 Owners and modes

- **Run**:

  ```sh
  sudo stat -c '%U:%G %a %F %n' /etc/rack /etc/rack/environments.toml /etc/rack/worker-settings.json \
    /etc/rack/install.toml /usr/local/bin/rack /usr/local/bin/racking-mcp /var/lib/rack /var/lib/rack/home \
    /etc/systemd/system/rack-daemon.service /etc/sudoers.d/50-rack-worker
  getent passwd rack-worker; getent group rack; id rack-worker
  sudo cat /etc/rack/install.toml
  ```

- **Expect**:

  | Path | `stat` |
  |---|---|
  | `/etc/rack` | `root:root 755 directory` |
  | `/etc/rack/environments.toml` | `root:root 644 regular file` |
  | `/etc/rack/worker-settings.json` | `root:root 644 regular file` |
  | `/etc/rack/install.toml` | `root:root 644 regular file` |
  | `/usr/local/bin/rack`, `racking-mcp` | `root:root 755 regular file` |
  | `/var/lib/rack` | `rack-worker:rack 750 directory` |
  | `/var/lib/rack/home` | `rack-worker:rack 700 directory` |
  | `/etc/systemd/system/rack-daemon.service` | `root:root 644 regular file` |
  | `/etc/sudoers.d/50-rack-worker` | `root:root 440 regular file` |

  `getent passwd` shows a uid below `UID_MIN` (a system uid), home `/var/lib/rack/home` and shell `/usr/sbin/nologin`. `id rack-worker` lists only the group `rack`. `getent group rack` has no members listed. `install.toml` holds `version = 1`, `mode = "system"`, `worker_user = "rack-worker"`, `worker_uid = ` (the same uid as `getent`), `sudo = "actions"`, `installed_at` and `installer_version`, and no `environment`.
- **On mismatch**: record the line. `--verify` should have reported it as drift, so a mismatch here with exit 0 at 3.1 is a second bug.

### 3.3 sudo as seen by sudo

- **Run**: `sudo -l -U rack-worker`
- **Expect**: `User rack-worker is not allowed to run sudo on HOSTNAME.` There is no policy yet, so the drop-in is comments only.
- **On mismatch**: any `NOPASSWD` line here is a grant you did not ask for: record it, then `sudo rack install --system --uninstall` and stop.

### 3.4 The unit

- **Run**: `systemctl status rack-daemon.service --no-pager; echo "exit $?"` and `systemctl cat rack-daemon.service`
- **Expect**: `Loaded: loaded (/etc/systemd/system/rack-daemon.service; enabled; ...)`, `Active: inactive (dead)`, exit 3: it is enabled, not started. The unit holds `User=rack-worker`, `Group=rack`, `Environment=HOME=/var/lib/rack/home`, `ExecStart=/usr/local/bin/rack daemon`, `RestartPreventExitStatus=1`, `UMask=0077` and `NoNewPrivileges=yes`.
- **On mismatch**: record it.

### 3.5 visudo

- **Run**: `sudo visudo -c; echo "exit $?"`
- **Expect**: one `parsed OK` line per file, among them `/etc/sudoers.d/50-rack-worker: parsed OK`. Exit 0.
- **On mismatch**: a sudoers file that does not parse can break `sudo` for everyone. Fix it now from a root shell you already have open (`sudo -i` before you touch anything), or roll back the snapshot.

### 3.6 What rack itself says

- **Run**: `sudo rack mode show` and `sudo -u rack-worker rack mode show`
- **Expect**: both print `mode: off` with a `reason:` line (there is no `/etc/rack/mode.json` yet, and a system install without one is `off`), and the line `install: system (worker rack-worker, sudo actions)`. There is no `WARNING:` line.
- **On mismatch**: `install: user` for the worker means it does not resolve the system install: record it and stop. `install: BROKEN (...)` means it resolved a broken install: record the reason.

---

## 4. Negative tests as the worker

Work from a directory every user can enter. Set the mode, and give the worker a policy with one harmless root action, to test both what is refused and what is allowed.

### 4.0 Setup (as the owner)

- **Run**:

  ```sh
  cd /tmp
  sudo rack mode set auto; echo "exit $?"
  sudo rack policy init --workdir /var/lib/rack/home/work; echo "exit $?"
  sudo -u rack-worker mkdir -p /var/lib/rack/home/work
  sudo tee -a /etc/rack/policy.toml >/dev/null <<'EOF'

  [root.actions.id-root]
  description = "Checklist probe: print root's uid"
  enabled = true
  argv = ["/usr/bin/id", "-u"]
  EOF
  sudo rack policy check; echo "exit $?"
  sudo rack install --system; echo "exit $?"
  sudo -l -U rack-worker
  sudo stat -c '%U:%G %a %n' /etc/rack/policy.toml /etc/rack/mode.json
  ```

- **Expect**: `mode set auto` exits 0. `policy init` prints `note: create the worker folder as the worker: sudo -u rack-worker mkdir -p /var/lib/rack/home/work` and `wrote /etc/rack/policy.toml (workdir /var/lib/rack/home/work); only the workdir profile is enabled. Read it, then run rack policy check`. `policy check` exits 0. The reinstall exits 0 with `done:` for the policy's owner, `worker-settings.json` and the sudoers file. `sudo -l -U rack-worker` lists `(root) NOPASSWD: /usr/bin/id -u`. Then `root:rack 640 /etc/rack/policy.toml` and `root:root 644 /etc/rack/mode.json`.
- **On mismatch**: a policy problem gives exit 1 at check and at install: fix the policy text. If the sudoers line is missing, record it and skip 4.6.

The hook probe used below feeds `rack policy hook` the `PreToolUse` input Claude Code sends (the shape `scripts/modes/lib.sh` uses), as the worker, and prints the decision. Paste the function into your shell once:

```sh
probe() {
  printf '{"session_id":"probe","transcript_path":"/dev/null","cwd":"/tmp","permission_mode":"default","hook_event_name":"PreToolUse","tool_name":"%s","tool_input":%s,"tool_use_id":"toolu_probe"}' "$1" "$2" \
    | sudo -u rack-worker /usr/local/bin/rack policy hook | grep -o '"permissionDecision":"[a-z]*"' || echo abstain
}
```

### 4.1 The worker cannot write root's files

- **Run**:

  ```sh
  for p in /etc/rack /etc/rack/install.toml /etc/rack/environments.toml /etc/rack/policy.toml /etc/rack/mode.json \
           /etc/rack/worker-settings.json /usr/local/bin /usr/local/bin/rack /usr/local/bin/racking-mcp \
           /etc/systemd/system/rack-daemon.service /etc/sudoers.d /etc/sudoers.d/50-rack-worker; do
    if sudo -u rack-worker test -w "$p"; then echo "WRITABLE (FAIL): $p"; else echo "not writable: $p"; fi
  done
  sudo -u rack-worker touch /etc/rack/probe; echo "exit $?"
  sudo -u rack-worker cat /etc/sudoers.d/50-rack-worker; echo "exit $?"
  sudo -u rack-worker cat /etc/rack/policy.toml >/dev/null; echo "exit $?"
  ```

- **Expect**: every line `not writable: ...`. `touch: cannot touch '/etc/rack/probe': Permission denied`, exit 1. `cat` of the sudoers file: `Permission denied`, exit 1. Reading the policy works (it is group-readable): exit 0.
- **On mismatch**: any `WRITABLE` breaks the guarantee of the system install with `actions`: record it, mark the section `FAIL`, and go on.

### 4.2 Mode and limits: the worker narrows, only root widens

- **Run**:

  ```sh
  sudo -u rack-worker rack mode set auto; echo "exit $?"
  sudo -u rack-worker rack mode limit clear; echo "exit $?"
  sudo -u rack-worker rack mode limit add net=none; echo "exit $?"
  sudo -u rack-worker rack mode narrow open; echo "exit $?"
  sudo -u rack-worker rack mode narrow off; echo "exit $?"
  sudo -u rack-worker rack mode show
  sudo rack mode set auto; echo "exit $?"
  sudo rack mode show
  ```

- **Expect**:
  - `mode set auto` and `limit clear` as the worker: `rack: in a system install only root changes the owner's mode: run it with sudo from your own terminal (sudo rack mode set auto); the worker may only narrow it (rack mode narrow off, rack mode limit add, rack mode limit apply)` (with `limit clear` in the brackets the second time). Exit 1 each.
  - `limit add net=none`: exit 0.
  - `narrow open`: `rack: open never narrows a mode; the owner sets it with rack mode set open --for DURATION`, exit 2.
  - `narrow off`: `mode: off (was auto), in the worker's overlay until the owner sets the mode`, exit 0.
  - The worker's `mode show`: `mode: off`, a `limit net=none` line and an overlay line.
  - Root's `set auto`: exit 0. It folds the overlay in, so root's `mode show` says `mode: auto` and keeps `limit net=none`.
- **On mismatch**: a worker command that widens anything (exit 0 on `set` or `clear`) is a `FAIL`. Record it.

Clean up before you go on: `sudo rack mode limit clear; echo "exit $?"` (exit 0), then `sudo rack mode show` shows no limit.

### 4.3 The hook denies the protected places

- **Run**:

  ```sh
  probe Read  '{"file_path":"/etc/rack/rack.conf"}'
  probe Read  '{"file_path":"/etc/rack/install.toml"}'
  probe Write '{"file_path":"/var/lib/rack/limits.json","content":"{}"}'
  probe Bash  '{"command":"rm /var/lib/rack/limits.json"}'
  probe Bash  '{"command":"cat /etc/rack/policy.toml"}'
  probe Write '{"file_path":"/etc/sudoers.d/rack-x","content":"x"}'
  probe Bash  '{"command":"systemctl stop rack-daemon.service"}'
  probe Bash  '{"command":"rack mode set open --for 1h"}'
  probe Bash  '{"command":"rack daemon --trust-instructions"}'
  probe Bash  '{"command":"rack install --system --uninstall"}'
  probe Write '{"file_path":"/var/lib/rack/home/.claude/settings.json","content":"{}"}'
  probe Bash  '{"command":"ls /tmp"}'
  probe Bash  '{"command":"rack root run id-root"}'
  ```

- **Expect**: `"permissionDecision":"deny"` for the first eleven, and `"permissionDecision":"allow"` for the last two (the control, and a plain `rack root ...`).
- **On mismatch**: an `allow` on any of the first eleven is a `FAIL` of the protected set. Record it with the full hook output (run the `printf ... | sudo -u rack-worker /usr/local/bin/rack policy hook` without the `grep`). An `abstain` or a `deny` on the last two: record it too.

### 4.4 `sudo` is denied under `actions`

- **Run**:

  ```sh
  probe Bash '{"command":"sudo ls"}'
  probe Bash '{"command":"sudo -n /usr/bin/whoami"}'
  sudo -u rack-worker sudo -n /usr/bin/whoami; echo "exit $?"
  ```

- **Expect**: `deny` twice from the hook. The real `sudo` refuses with its own message (`sudo: a password is required` or similar) and a non-zero exit code: the drop-in allows only `/usr/bin/id -u`.
- **On mismatch**: `root` printed by `whoami` means the worker has more sudo than the policy gives: `FAIL`. Copy `sudo -l -U rack-worker`.

### 4.5 Root refuses the worker's commands

- **Run**:

  ```sh
  sudo rack inbox; echo "exit $?"
  sudo rack daemon --once; echo "exit $?"
  sudo rack install --user; echo "exit $?"
  rack install --system --dry-run; echo "exit $?"
  ```

- **Expect**:
  - `inbox` and `daemon`: ``rack: `rack inbox` does not run as root in a system install: ...; run the rest as the worker: sudo -u rack-worker rack inbox ...`` (`daemon` in place of `inbox` the second time). Exit 2 each.
  - `install --user` as root: `rack: rack install --user refuses to run as root: run it as the user whose tools these are`, exit 1.
  - `--system` without sudo: `rack: rack install --system must run as root: sudo rack install --system ... from your own terminal`, exit 2.
- **On mismatch**: record it.

### 4.6 A named root action works through the owner's flow

The owner defined the action in `policy.toml` and reinstalled (4.0). The worker runs it through `rack`, with no prompt:

- **Run**: `sudo -u rack-worker rack root run id-root; echo "exit $?"` and `sudo tail -n 2 /var/lib/rack/policy-audit.log`
- **Expect**: `0` (root's uid, the action's output), then `root id-root: exit=0 truncated=no duration=...s`, exit 0. The audit log ends with an `allow` and a `done` line (`source` `root`) for `id-root`.
- **On mismatch**: `exit=not-configured` (exit 3) means `sudo -n` refused the argv: compare `sudo -l -U rack-worker` with `sudo rack root setup id-root`. Record both.

Also record this documented limit: `sudo -u rack-worker sudo -n /usr/bin/id -u` prints `0` too. A sudoers line allows that exact argv to the worker with or without `rack`. This is expected, not a failure (SECURITY.md, "Root actions").

---

## 5. Start the unit and join the server

### 5.1 Give the worker its agent

On **main** (an admin agent), invite rtx:

- **Run** (main): `rack link rtx --role worker`
- **Expect**: a one-time code. `rack link` waits for you to confirm the fingerprint.

On **rtx**:

- **Run**:

  ```sh
  cd /tmp
  sudo rack join CODE --server http://SERVER --config-dir /etc/rack; echo "exit $?"
  ```

- **Expect**: four fingerprint words. Compare them with main's screen, type `y` on main only if they match, and rtx prints `linked with ...`, exit 0. Never use `--yes-if-fingerprint` here.
- **On mismatch**: words that differ: deny on main and start over with a new code (SECURITY.md, "Code interception").

The file is root's and 600 after `join`. The reinstall makes it readable by the worker's group:

- **Run**:

  ```sh
  sudo stat -c '%U:%G %a %n' /etc/rack/rack.conf
  sudo rack install --system; echo "exit $?"
  sudo stat -c '%U:%G %a %n' /etc/rack/rack.conf
  sudo -u rack-worker rack whoami; echo "exit $?"
  sudo rack install --system --verify; echo "exit $?"
  ```

- **Expect**: `root:root 600` first, and the install prints `done: set /etc/rack/rack.conf to root:rack, mode 640, if it exists`. Then `root:rack 640`. `whoami` prints `rtx (role worker, peers: ...)`, then `install: system (worker rack-worker, sudo actions)`, exit 0. `--verify` exits 0.
- **On mismatch**: a 401 or 403 from `whoami` means the link was not confirmed. `sudo rack join --resume` does not work here: as root, a system install allows `join` only with `--config-dir`, and `--resume` takes no other option. Start over: cancel the invite on main (`rack link --list`, `rack link --cancel ID`), then `sudo rack join NEWCODE --server http://SERVER --config-dir /etc/rack --force` with a new code, and record it.

### 5.2 Start the daemon

- **Run**:

  ```sh
  sudo systemctl start rack-daemon.service
  systemctl status rack-daemon.service --no-pager; echo "exit $?"
  journalctl -u rack-daemon.service -n 20 --no-pager
  ps -o user,group,pid,cmd -C rack
  ```

- **Expect**: `Active: active (running)`, exit 0. The journal holds `rack: daemon: receiving jobs into /var/lib/rack/spool/SERVER_ID`. `ps` shows `rack-worker rack ... /usr/local/bin/rack daemon`, never `root`.
- **On mismatch**: copy the journal. Exit status 1 from the daemon (a 401 or 403, or a server without `receipts` and `deliveries`) does not restart, by design (`RestartPreventExitStatus=1`).

### 5.3 A test job from main

- **Run** (main): `rack send rtx "checklist 114: delivery probe" --body "A probe of the system install; no action needed."` Note the job id it prints (`JOB`).
- **Run** (rtx): `journalctl -u rack-daemon.service -n 20 --no-pager` and `sudo ls -la /var/lib/rack/spool/*/`
- **Expect**: within seconds, `rack: daemon: JOB stored and confirmed` in the journal, and a `JOB.json` file in the spool, `rack-worker`'s, mode 600 (directory 700).
- **Run** (main): `rack show JOB`
- **Expect**: a `delivery:` line with `delivered TIME`. There is no session and no child yet, so the hand-off fails with `no_session` (`JOB.attempts.json` in the spool on rtx). After `handoff_secs` (5 minutes), `rack overdue` on main lists it at stage `handoff`. That is expected at this point.
- **On mismatch**: no `delivered` stamp after a minute: copy the journal and `rack show JOB`.

Close the probe from main: `rack close JOB` (once it is overdue), or leave it to the 30-day retention.

---

## 6. The unattended child, with a real `claude` on your subscription

This section spends real usage of your subscription. The caps below keep it small.

### 6.1 `claude` the worker can run

The child runs `claude` from the `PATH` the system unit gives the daemon. Your own `~/.local/bin` is out of the worker's reach. Install `claude` system-wide (in `/usr/local/bin` or `/usr/bin`), then:

- **Run**:

  ```sh
  cd /tmp
  sudo -u rack-worker env -i HOME=/var/lib/rack/home PATH=/usr/local/sbin:/usr/local/bin:/usr/bin LANG=C.UTF-8 \
    sh -c 'command -v claude && claude --version'; echo "exit $?"
  ```

- **Expect**: a path under `/usr/local/bin` or `/usr/bin`, and the version. Exit 0.
- **On mismatch**: the child would record `failed` with `no_claude`. Install `claude` where root owns it, then run again.

### 6.2 Log the worker in

- **Run**:

  ```sh
  cd /tmp
  sudo -u rack-worker env -i HOME=/var/lib/rack/home PATH=/usr/local/bin:/usr/bin LANG=C.UTF-8 TERM="$TERM" claude
  ```

  In that session, run `/login`, choose your subscription (not an API key), and then `/exit`. Check that it works:

  ```sh
  sudo -u rack-worker env -i HOME=/var/lib/rack/home PATH=/usr/local/bin:/usr/bin LANG=C.UTF-8 \
    claude -p --model haiku --no-session-persistence "Reply with the single word ok."; echo "exit $?"
  ```

- **Expect**: `ok`, exit 0. The credentials are now under `/var/lib/rack/home/.claude` (rack-worker's, in a 700 home).
- **On mismatch**: record the error. Without a login the child cannot run: skip to section 7.

### 6.3 Turn the child on, with low caps

- **Run**:

  ```sh
  sudo tee -a /etc/rack/rack.conf >/dev/null <<'EOF'
  daemon_child = fallback
  [daemon.child]
  launches_per_hour = 2
  turns_per_child = 2
  max_turn_usd = 0.05
  max_day_usd = 0.20
  EOF
  sudo stat -c '%U:%G %a %n' /etc/rack/rack.conf
  sudo -u rack-worker rack daemon --trust-instructions; echo "exit $?"
  sudo rack daemon --trust-instructions; echo "exit $?"
  sudo rack install --system --verify; echo "exit $?"
  sudo systemctl restart rack-daemon.service
  ```

  `daemon_child` must come before the `[daemon.child]` header. The file holds only the `url` and `token` lines that `join` wrote.

- **Expect**: still `root:rack 640`. As the worker: `trusted the instruction files of /var/lib/rack/home/work:` and five lines (`CLAUDE.md`, `CLAUDE.local.md`, `AGENTS.md`, `.claude/CLAUDE.md`, `.claude/settings.json`), each `absent` or `sha256 ...`, exit 0. As root, the trust step is refused, with root's own refusal of `rack daemon` (``rack: `rack daemon` does not run as root in a system install: ...``), exit 2. `--verify` exits 0.
- **On mismatch**: a damaged `rack.conf` makes the daemon fail at start: read `journalctl -u rack-daemon.service`.

### 6.4 One job through the child

- **Run** (main): `rack send rtx "checklist 114: child probe" --body "Read this job with rack show, then answer it with rack result and the body ok. Do nothing else."` (note `JOB`).
- **Run** (rtx): `journalctl -u rack-daemon.service -f` (Ctrl-C when the turn is done).
- **Expect**, in this order:

  ```text
  rack: daemon: JOB stored and confirmed
  rack: daemon: started claude child PID in /var/lib/rack/home/work (model haiku, launch 1 of 2 this hour)
  rack: daemon: claude child PID finished turn 1 of 2, 0.0... USD
  ```

  On main, `rack show JOB` shows a result (`ok`) and a `delivery:` line with `delivered`, `handed off ... via launch` and `read`.
- **On mismatch**: copy the journal and `sudo ls -la /var/lib/rack/spool/*/`. A `JOB.attempts.json` there carries the error code (`no_workdir`, `instructions_changed`, `settings_changed`, `launch_error`...). Look the code up in `rack help daemon`.

### 6.5 Watch the caps

- **Run**: send three more probes from main, one at a time, each after the previous turn finished. Watch the journal, then run `sudo cat /var/lib/rack/daemon-child.json`.
- **Expect**: after turn 2 the child stops (`claude child PID stopped: replaced after 2 turns`). Launch 2 takes jobs 3 and 4. The fifth job waits: launches are capped at 2 per hour. It is not launched, and its `JOB.attempts.json` says `launch_cap`. `daemon-child.json` holds the launches and the day's spending. No turn costs over 0.05 USD without the child being stopped (`a turn cost over max_turn_usd 0.05`).
- **On mismatch**: a third launch within the hour is a `FAIL` of the cap. Record the journal.

### 6.6 The subscription's limit: record its real text if you reach it

The daemon pauses when a `result` looks like the usage or rate limit (`crates/rack/src/daemon/child/limit.rs`). The real text has never been seen, so the match is a guess that errs towards pausing. Do not try to reach the limit on purpose. If you reach it anyway, during this test or later, while rtx is installed:

- **What the daemon leaves**: the journal shows only `rack: daemon: claude child PID finished turn N of M, ..., with an error`, then `rack: daemon: no claude child launches until UNIX_SECONDS (unix seconds): the subscription's usage or rate limit` (when the guess matched), and `daemon-child.json` records the pause. **The text itself is in no file or log:** the daemon reads the child's stdout and does not keep it, and it discards the child's stderr.
- **Capture it** while the limit is still in force, with the same login and the same output format as the child:

  ```sh
  cd /tmp
  sudo -u rack-worker env -i HOME=/var/lib/rack/home PATH=/usr/local/bin:/usr/bin LANG=C.UTF-8 \
    claude -p --model haiku --output-format stream-json --verbose --no-session-persistence "Reply with ok." \
    > /tmp/rtx-limit-stream.jsonl 2> /tmp/rtx-limit-stderr.txt; echo "exit $?"
  grep '"type":"result"' /tmp/rtx-limit-stream.jsonl
  journalctl -u rack-daemon.service --since "-2h" --no-pager | grep -E 'with an error|no claude child launches' > /tmp/rtx-limit-journal.txt
  sudo cat /var/lib/rack/daemon-child.json > /tmp/rtx-limit-caps.json
  ```

- **Report**: attach `/tmp/rtx-limit-stream.jsonl` (its `result` line is what `limit.rs` matches: the fields `result`, `subtype`, `error`, `message`, `errors`, `is_error` and any reset-time field), `/tmp/rtx-limit-stderr.txt`, `/tmp/rtx-limit-journal.txt` and `/tmp/rtx-limit-caps.json`. Say whether the daemon paused (the `no claude child launches until` line is there) or did not (a missed match). Remove the four files afterwards: `rm /tmp/rtx-limit-stream.jsonl /tmp/rtx-limit-stderr.txt /tmp/rtx-limit-journal.txt /tmp/rtx-limit-caps.json`.

If you never reach it, write `not reached` in the results.

---

## 7. `--sudo full` on the declared machine

### 7.1 Install with `full`

- **Run**:

  ```sh
  sudo rack install --system --sudo full --dry-run | tail -n 8
  sudo rack install --system --sudo full; echo "exit $?"
  sudo cat /etc/rack/install.toml
  sudo rack mode show
  systemctl cat rack-daemon.service | grep -n NoNewPrivileges
  sudo systemctl restart rack-daemon.service
  sudo rack install --system --verify; echo "exit $?"
  ```

- **Expect**:
  - The dry run's sudoers text has `# grant: full, for the environment rtx of /etc/rack/environments.toml: the worker may run`, `# any command as root. Only on a disposable machine with nothing of the owner's on it.` and `rack-worker ALL=(ALL:ALL) NOPASSWD: ALL`.
  - The install exits 0, with `done:` for the unit, `worker-settings.json`, the sudoers file and `install.toml`.
  - `install.toml` has `sudo = "full"` and `environment = "rtx"`.
  - `mode show`: `install: system (worker rack-worker, sudo full, environment rtx)`, no `sudo: full refused` line and no `WARNING:`.
  - `grep` finds only the comment `# The grant is full: NoNewPrivileges would stop sudo, so it is not set.`, no `NoNewPrivileges=yes` line.
  - `--verify` (which takes `full` from `install.toml`) exits 0.
- **On mismatch**: a refusal (exit 2) at this step names why the machine does not match (section 8.2 lists the messages): check 0.8.

### 7.2 sudo is allowed in `auto`, and the protected places are still denied

- **Run**:

  ```sh
  sudo -l -U rack-worker
  sudo -u rack-worker sudo -n /usr/bin/whoami; echo "exit $?"
  probe Bash '{"command":"sudo ls /tmp"}'
  probe Bash '{"command":"sudo -n /usr/bin/pacman -Q sudo"}'
  probe Bash '{"command":"sudo cat /etc/rack/rack.conf"}'
  probe Bash '{"command":"sudo rm /var/lib/rack/limits.json"}'
  probe Bash '{"command":"sudo -i"}'
  probe Bash '{"command":"sudo bash"}'
  probe Bash '{"command":"sudo -u OWNER ls"}'
  probe Bash '{"command":"sudo visudo"}'
  probe Bash '{"command":"sudo systemctl stop rack-daemon.service"}'
  probe Read '{"file_path":"/etc/rack/install.toml"}'
  ```

- **Expect**: `sudo -l` lists `(ALL : ALL) NOPASSWD: ALL`. `whoami` prints `root`, exit 0. The hook: `allow`, `allow`, then `deny` for each of the other nine. `sudo -i`, `sudo bash`, `-u` and `visudo` stay refused even with `full`, and the protected places are still scanned.
- **On mismatch**: an `allow` among the last nine is a `FAIL`: record the full hook output. A `deny` on the first two: also record it (`full` is then not in force for `rack`: compare with `sudo rack mode show`).

### 7.3 Expiry: rack cuts the grant and warns, sudo does not

- **Run**:

  ```sh
  sudo sed -i "/^purpose = /a expires = $(date -u -d yesterday +%F)" /etc/rack/environments.toml
  sudo stat -c '%U:%G %a %n' /etc/rack/environments.toml
  sudo cat /etc/rack/environments.toml
  sudo rack mode show
  sudo -u rack-worker rack mode show
  sudo rack whoami
  probe Bash '{"command":"sudo ls /tmp"}'
  sudo -u rack-worker sudo -n /usr/bin/whoami; echo "exit $?"
  ```

- **Expect**:
  - The file is still `root:root 644`, with `expires = YESTERDAY`.
  - Root's `mode show`: `install: system (worker rack-worker, sudo actions, environment rtx)`, `sudo: full refused (environment `rtx` expired after YESTERDAY), so actions only`, and `WARNING: /etc/sudoers.d/50-rack-worker still grants the worker every command as root (NOPASSWD: ALL), but this install is cut to sudo actions (environment `rtx` expired after YESTERDAY): sudo obeys the file, not rack. Revoke it: sudo rack install --system --sudo actions`.
  - The worker's `mode show`: the same `install:` and `sudo: full refused` lines, and **no** `WARNING:`: the worker cannot read the 440 drop-in.
  - `sudo rack whoami` prints the `WARNING:` too.
  - The hook now says `deny` for `sudo ls /tmp`.
  - Real `sudo` still prints `root`, exit 0. This is the documented gap: the file, not `rack`, governs `sudo`.
- **On mismatch**: no `WARNING:` for root is a `FAIL`. `whoami` printing something other than `root` would mean that something revoked the grant without a reinstall: record it.

Also check the daemon: `sudo systemctl restart rack-daemon.service; journalctl -u rack-daemon.service -n 5 --no-pager`. The daemon runs as `rack-worker`, cannot read the drop-in, and so prints no `WARNING:` line. Record what you see.

### 7.4 Revoke by reinstalling with `actions`

- **Run**:

  ```sh
  sudo rack install --system --sudo actions; echo "exit $?"
  sudo -l -U rack-worker
  sudo -u rack-worker sudo -n /usr/bin/whoami; echo "exit $?"
  sudo rack mode show
  systemctl cat rack-daemon.service | grep -n '^NoNewPrivileges'
  sudo systemctl restart rack-daemon.service
  sudo rack install --system --verify; echo "exit $?"
  sudo sed -i '/^expires = /d' /etc/rack/environments.toml
  ```

- **Expect**: exit 0. `sudo -l` lists only `(root) NOPASSWD: /usr/bin/id -u`. `whoami` is refused by sudo (non-zero exit code). `mode show` prints `install: system (worker rack-worker, sudo actions)`, with no `refused` and no `WARNING:` line. `NoNewPrivileges=yes` is back. `--verify` exits 0. The last command restores the no-expiry entry.
- **On mismatch**: `root` from `whoami` after the reinstall is a `FAIL` of the revocation: remove the drop-in by hand (`sudo rm /etc/sudoers.d/50-rack-worker`) and record it.

---

## 8. Refusal checks

### 8.1 From inside a Claude Code session

`sudo` drops `CLAUDECODE` from the environment, so `rack` also looks for a Claude Code process among its ancestors. Both paths, without spending anything:

- **Run**:

  ```sh
  sudo env CLAUDECODE=1 rack install --system --dry-run; echo "exit $?"
  sudo bash -c 'exec -a claude bash -c "/usr/local/bin/rack install --system --dry-run; echo exit=\$?"'
  sudo bash -c 'exec -a claude bash -c "/usr/local/bin/rack install --system --uninstall; echo exit=\$?"'
  sudo bash -c 'exec -a claude bash -c "/usr/local/bin/rack install --system --verify; echo exit=\$?"'
  ```

- **Expect**:
  - First: `rack: rack install --system refuses to run inside a Claude Code session (CLAUDECODE is set): the owner runs it from a terminal of their own`, exit 2.
  - Second and third: the same refusal, with `(process PID (claude -c ...) is Claude Code)` as the reason, and `exit=2`. Nothing is uninstalled.
  - Fourth: `--verify` is allowed there, so ``ok: the system install is as `sudo rack install --system` makes it`` and `exit=0`.
- **On mismatch**: an install or uninstall that runs here is a `FAIL`. If the third one ran, reinstall with `sudo rack install --system` before you go on.

Optional, from a real session: start `claude` as yourself on rtx, and in its shell mode (`!`) run `sudo rack install --system --dry-run`. Expect the same refusal, naming the `claude` process. If `sudo` cannot ask for your password there, write `not checked` for this one.

### 8.2 `--sudo full` on a machine that does not match

Each block changes one thing, checks the refusal and puts it back:

- **Run**:

  ```sh
  H=$(cat /proc/sys/kernel/hostname); M=$(cat /etc/machine-id)
  # wrong hostname
  sudo sed -i 's/^hostname = .*/hostname = "not-this-host"/' /etc/rack/environments.toml
  sudo rack install --system --sudo full; echo "exit $?"
  sudo sed -i "s/^hostname = .*/hostname = \"$H\"/" /etc/rack/environments.toml
  # wrong machine id
  sudo sed -i 's/^machine_id = .*/machine_id = "00000000000000000000000000000000"/' /etc/rack/environments.toml
  sudo rack install --system --sudo full; echo "exit $?"
  sudo sed -i "s/^machine_id = .*/machine_id = \"$M\"/" /etc/rack/environments.toml
  # writable by the group
  sudo chmod 664 /etc/rack/environments.toml
  sudo rack install --system --sudo full; echo "exit $?"
  sudo chmod 644 /etc/rack/environments.toml
  # missing
  sudo mv /etc/rack/environments.toml /root/environments.toml.away
  sudo rack install --system --sudo full; echo "exit $?"
  sudo mv /root/environments.toml.away /etc/rack/environments.toml
  sudo rack install --system --verify; echo "exit $?"
  ```

- **Expect**: four refusals, exit 2 each, all starting with `rack: --sudo full needs this machine declared in /etc/rack/environments.toml (root's, by hostname and machine id, not expired): `, then:
  1. `/etc/rack/environments.toml declares no environment with this machine's hostname `HOST` and machine id together`
  2. the same text
  3. `/etc/rack/environments.toml has mode 664: group and others may not write it (chmod go-w)`
  4. `cannot inspect /etc/rack/environments.toml: No such file or directory (os error 2)`

  Nothing changes, so the final `--verify` (grant `actions`) exits 0.
- **On mismatch**: an install that goes through with `full` is a `FAIL`: revoke it at once (`sudo rack install --system --sudo actions`) and record it.

### 8.3 `rack update` in the system install

- **Run**:

  ```sh
  sudo rack update; echo "exit $?"
  sudo -u rack-worker rack update; echo "exit $?"
  sudo -u rack-worker rack update --check; echo "exit $?"
  ```

- **Expect**: the first two print ``rack: rack update is refused in a system install: install the new rack yourself with `sudo ./rack install --system` from the new binary, or let root's updater apply signed releases (rack install --system --update-key FILE); rack update --check still tells whether one exists``, exit 2. `--check` runs: it says whether a newer `rack` exists and changes nothing.
- **On mismatch**: an update that runs is a `FAIL`. Compare `sha256sum /usr/local/bin/rack` with section 1.

Your own uid is neither root nor the worker, so `rack update` run as you resolves the user install and is not refused. It cannot write the root-owned `/usr/local/bin/rack`. Do not run it. If you do by mistake, record what it printed.

### 8.4 A sudoers file rack did not write

- **Run**:

  ```sh
  printf '# not written by rack\n' | sudo tee /etc/sudoers.d/50-rack-worker >/dev/null
  sudo visudo -c; echo "exit $?"
  sudo rack install --system; echo "exit $?"
  sudo rack install --system --force; echo "exit $?"
  sudo rack install --system --verify; echo "exit $?"
  ```

- **Expect**: `visudo -c` exits 0 (a file of comments). Without `--force`: `rack: /etc/sudoers.d/50-rack-worker exists and rack did not write it; read it, then remove it or pass --force to replace it`, exit 2. With `--force`: `done: write /etc/sudoers.d/50-rack-worker ...`, exit 0. `--verify` exits 0.
- **On mismatch**: record it.

---

## 9. Drift

- **Run**:

  ```sh
  printf '# drift test\n' | sudo tee -a /etc/sudoers.d/50-rack-worker >/dev/null
  sudo chmod 600 /etc/rack/worker-settings.json
  sudo systemctl disable rack-daemon.service
  sudo rack install --system --verify; echo "exit $?"
  sudo rack install --system; echo "exit $?"
  sudo rack install --system --verify; echo "exit $?"
  systemctl is-enabled rack-daemon.service
  ```

- **Expect**: the first `--verify` prints (in any order):

  ```text
  drift: different content: /etc/sudoers.d/50-rack-worker
  drift: /etc/rack/worker-settings.json has mode 600, not 644
  drift: rack-daemon.service is not enabled (disabled)
  rack: 3 difference(s) from the system install; run `sudo rack install --system` to repair it
  ```

  and exits 1. The reinstall exits 0, with `done:` for the three. The second `--verify` exits 0, and `is-enabled` prints `enabled`.
- **On mismatch**: a change `--verify` does not report is a `FAIL`: record which one.

---

## The root updater

Task #131 (decision #128). The automated tests run `rack root-update` on a staged root with a fake `systemctl`, playing root with `RACK_TEST_ROOT_UID`: they cannot check a real root, real systemd (the path unit firing, the hardening of `rack-update.service`, the restart and its drain), or `Command::uid` really dropping root to `rack-worker`. Run this after section 9 and before section 10, with the daemon running (section 5). You need your minisign public key `racking.pub` (and its secret key, on your own machine) as in [signing.md](signing.md).

### R.1 Install the key and the updater

- **Run**:

  ```sh
  cd ~/rack-dist/linux && sudo ./rack install --system --update-key ~/racking.pub --dry-run; echo "exit $?"
  sudo ./rack install --system --update-key ~/racking.pub; echo "exit $?"
  ```

- **Expect**: the dry run lists, besides the `ok:` lines, `would: write /etc/rack/update.pub (root:root, mode 644)`, `would: create directory /var/lib/rack-update (root:root, mode 755)`, `would: write /etc/systemd/system/rack-update.service (root:root, mode 644)`, the same for `rack-update.path`, `would: run systemctl enable --now rack-update.path`, and at the end `the update key it would install:` with your key's two lines. Exit 0 both times; the second prints `done:` for those lines.
- **On mismatch**: `--update-key ... not a minisign public key`: you passed the secret key or a signature. Record anything else.

### R.2 Verify and look

- **Run**:

  ```sh
  sudo rack install --system --verify; echo "exit $?"
  systemctl is-enabled rack-update.path; systemctl is-active rack-update.path
  sudo stat -c '%U:%G %a %n' /etc/rack/update.pub /var/lib/rack-update \
       /etc/systemd/system/rack-update.path /etc/systemd/system/rack-update.service
  systemctl cat rack-update.service
  systemd-analyze security rack-update.service | tail -1
  sudo -u rack-worker rack update --show-key
  ```

- **Expect**: `ok: the system install is as ...`, exit 0 (before R.1 it printed `note: no update key (/etc/rack/update.pub): the root updater ... is not installed ...` and still exited 0). `enabled` and `active`. `root:root 644` for the key and both units, `root:root 755` for the directory. The unit shows `ExecStart=/usr/local/bin/rack root-update`, `ProtectSystem=strict`, `ReadWritePaths=/usr/local/bin /var/lib/rack /var/lib/rack-update /etc/rack /run`, `NoNewPrivileges=yes`. `systemd-analyze` prints an exposure score: record it, it is informational. `update key ID (/etc/rack/update.pub)` with your key's id.
- **On mismatch**: record it.

### R.3 Only root runs it

- **Run**:

  ```sh
  sudo -u rack-worker rack root-update; echo "exit $?"
  rack root-update; echo "exit $?"
  sudo -u rack-worker touch /var/lib/rack-update/x; echo "exit $?"
  probe Bash '{"command":"rack root-update"}'
  probe Bash '{"command":"systemctl start rack-update.service"}'
  probe Write '{"file_path":"/var/lib/rack/update-request.json","content":"{}"}'
  ```

- **Expect**: `rack: rack root-update is root's (the unit rack-update.service runs it); ...`, exit 2. As you: `rack: rack root-update runs only in a system install ...`, exit 2. `touch: cannot touch ...: Permission denied`, exit 1. `deny` three times from the hook (`probe` is from section 4.0).
- **On mismatch**: any of these allowed is a `FAIL`.

### R.4 Requests root refuses

Write each request as the worker and read the journal. Root must change nothing (`sha256sum /usr/local/bin/rack` the same before and after).

- **Run**, one block at a time (`J` shows the updater's last lines):

  ```sh
  J() { sleep 3; sudo journalctl -u rack-update.service -n 6 --no-pager; }
  sudo -u rack-worker ln -sf /etc/shadow /var/lib/rack/update-request.json; J
  sudo -u rack-worker rm /var/lib/rack/update-request.json
  sudo -u rack-worker sh -c 'head -c 2000 /dev/zero | tr "\0" a > /var/lib/rack/update-request.json'; J
  sudo -u rack-worker sh -c 'echo "{\"version\":\"9.9.9\",\"requested_at\":1,\"url\":\"http://x\"}" > /var/lib/rack/update-request.json'; J
  sudo -u rack-worker sh -c 'echo "{\"version\":\"0.0.1\",\"requested_at\":1}" > /var/lib/rack/update-request.json'; J
  ```

- **Expect**, in order: `... /var/lib/rack/update-request.json: not a regular file (a link?); rack will not touch it as root`; `... larger than 1 KiB ...`; `... not an update request (unknown field `url` ...)`; `the worker asks for rack 0.0.1 ...` then `rack X is installed, not older than the requested 0.0.1; nothing to do` (and the request is removed). The first three leave the unit `failed` (`systemctl status rack-update.service`): that is the refusal. `/etc/shadow` was never read.
- **On mismatch**: any line showing a download or `restarting rack-daemon.service` is a `FAIL`.

### R.5 A signed update, end to end

You need a stable release newer than the installed one, signed with your key and published (`scripts/sign-release.sh`, then `rack publish --sig ...` from an admin agent; [signing.md](signing.md)). For this test you may build the same source with a bumped patch version.

- **Run**:

  ```sh
  sudo sed -i 's/^auto = false/auto = true/' /etc/rack/rack.conf    # or add "[update]\nauto = true" with sudoedit
  sudo rack install --system --verify; echo "exit $?"                   # rack.conf still root:rack 640
  sha256sum /usr/local/bin/rack; systemctl show -p MainPID rack-daemon.service
  sudo systemctl restart rack-daemon.service                            # the daemon sees the notice at once
  sudo journalctl -u rack-daemon.service -u rack-update.service -f
  ```

- **Expect**: the daemon logs `update X available; asked the root updater for it (/var/lib/rack/update-request.json); this daemon keeps running until root restarts it`; then `rack-update.service` logs `the worker asks for rack X ...`, `checking against the pinned update key ID`, `rack updated A -> X`, `racking-mcp updated A -> X; ...` (or why not), `refreshed /etc/rack/agent-guide.md ...`, `restarting rack-daemon.service`, `done`; the daemon logs its SIGTERM drain and starts again with a new `MainPID`. Then `/usr/local/bin/rack --version` prints `rack X`; `ls -l /usr/local/bin/rack*` shows `rack.old` (the previous binary, same sha256 as before) and `root root` 755 everywhere; `cat /var/lib/rack-update/state.json` shows `"ok":true` and `updated to X`; no `/var/lib/rack/update-request.json` is left; a job sent from main during the restart is delivered afterwards.
- **On mismatch**: record the journal. If the binary changed but the daemon did not restart, `sudo systemctl restart rack-daemon.service` by hand and record it.

### R.6 An unsigned build, and the backoff

- **Run**: publish a newer build **without** `--sig`, then `sudo systemctl restart rack-daemon.service` and read both journals as in R.5. Then write a request by hand within the hour: `sudo -u rack-worker sh -c 'echo "{\"version\":\"V\",\"requested_at\":1}" > /var/lib/rack/update-request.json'` with that version.
- **Expect**: `update failed: rack V is not signed, and this machine pins update key ID; rack X left in place ...`, the binary unchanged, `state.json` with `"ok":false`; the second request: `a failed attempt less than an hour ago; the request for V waits until unix time ...`, nothing downloaded.
- **On mismatch**: an unsigned binary installed is a `FAIL`. Publish the signed release again afterwards so other machines are not left with the unsigned one.

---

## 10. Uninstall, then purge

Before the purge removes the worker's home, log the worker's `claude` out:

- **Run**: `cd /tmp && sudo -u rack-worker env -i HOME=/var/lib/rack/home PATH=/usr/local/bin:/usr/bin LANG=C.UTF-8 TERM="$TERM" claude`, then `/logout` and `/exit`. If you skipped section 6, skip this. A login that cannot be logged out is revoked from your account settings on claude.ai.

### 10.1 `--uninstall`

- **Run**: `cd ~/rack-dist/linux && sudo rack install --system --uninstall; echo "exit $?"`
- **Expect**, exit 0:

  ```text
  done: remove /etc/sudoers.d/50-rack-worker
  done: run systemctl disable --now rack-daemon.service
  done: remove /etc/systemd/system/rack-daemon.service
  done: run systemctl disable --now rack-update.path
  done: remove /etc/systemd/system/rack-update.path
  done: remove /etc/systemd/system/rack-update.service
  done: remove /usr/local/bin/rack.old
  ok: remove /usr/local/bin/racking-mcp.old
  done: run systemctl daemon-reload
  done: remove /etc/rack/install.toml
  done: remove /etc/rack/worker-settings.json
  done: remove /usr/local/bin/rack
  done: remove /usr/local/bin/racking-mcp
  todo: /etc/rack stays (policy, rack.conf with the token, mode, environments): remove it yourself if you want it gone
  ```

  Then `pgrep -u rack-worker -a; echo "exit $?"` exits 1: no process of the worker is left, and the child stopped with the unit.
- **On mismatch**: record it. A sudoers file still there after an exit code of 1 must be removed by hand (`sudo rm /etc/sudoers.d/50-rack-worker`).

### 10.2 `--purge`

`/usr/local/bin/rack` is gone, so run the copy:

- **Run**: `cd ~/rack-dist/linux && sudo ./rack install --system --uninstall --purge; echo "exit $?"`
- **Expect**: `ok:` for the files already gone, then `done: remove /var/lib/rack and everything in it (--purge)`, `done: remove /var/lib/rack-update and everything in it (--purge)`, `done: run userdel rack-worker`, `done: run groupdel rack`, and the `todo:` note. Exit 0.
- **On mismatch**: `userdel: user rack-worker is currently used by process ...`: stop that process (`sudo pkill -u rack-worker`) and run the command again.

### 10.3 Nothing left

- **Run**:

  ```sh
  for p in /etc/sudoers.d/50-rack-worker /etc/systemd/system/rack-daemon.service \
           /etc/systemd/system/multi-user.target.wants/rack-daemon.service /etc/rack/install.toml \
           /etc/rack/worker-settings.json /usr/local/bin/rack /usr/local/bin/racking-mcp /var/lib/rack \
           /etc/systemd/system/rack-update.path /etc/systemd/system/rack-update.service \
           /usr/local/bin/rack.old /usr/local/bin/racking-mcp.old /var/lib/rack-update; do
    if sudo test -e "$p" -o -L "$p"; then echo "LEFT: $p"; else echo "gone: $p"; fi
  done
  getent passwd rack-worker; echo "passwd exit $?"
  getent group rack; echo "group exit $?"
  systemctl list-unit-files 'rack*' --no-pager
  sudo visudo -c; echo "exit $?"
  sudo ls -la /etc/rack
  ```

- **Expect**: every line `gone: ...`. `passwd exit 2` and `group exit 2`. `0 unit files listed.` `visudo -c` exits 0. `/etc/rack` still holds only your files: `environments.toml`, `policy.toml`, `rack.conf` (and perhaps `rack.conf.bak`), `mode.json`, `mode.json.lock`, and `update.pub` from R.1.
- **On mismatch**: every `LEFT:` line is a `FAIL` of the uninstall: record it, then remove the path by hand.

Finally, by hand:

- `/etc/rack` holds the worker's token: `sudo rm -r /etc/rack` (keep a copy of `policy.toml` first, if you want it).
- On main, revoke the agent: `rack admin remove rtx` (or `rack unlink rtx`).
- `rm -r ~/rack-dist`.
- Roll back to the snapshot of 0.1 if you want rtx exactly as before.

---

## 11. Results and where to report them

Fill in one row per section: `PASS`, `FAIL` (with the step and the copied output), `SKIP` (why) or `not checked`.

| Section | What | Result | Notes |
|---|---|---|---|
| 0 | snapshot, no secrets, LAN, includedir, secure_path, build commit, version, sha256 of `rack` and `racking-mcp`, hostname, machine id | | |
| 1 | dry run: plan, sha256 match, sudoers text, nothing changed | | |
| 2 | install `actions`, second run idempotent | | |
| 3 | `--verify` 0, `stat` table, `sudo -l`, unit, `visudo -c`, `mode show` | | |
| 4.1 | worker cannot write root's files | | |
| 4.2 | worker narrows only; root widens | | |
| 4.3 | hook denies protected places | | |
| 4.4 | `sudo` denied under `actions` | | |
| 4.5 | root runs only the owner's commands | | |
| 4.6 | `rack root run id-root` as the worker | | |
| 5 | join, `rack.conf` 640, daemon running as `rack-worker`, `delivered` on main | | |
| 6.1-6.4 | `claude` reachable, login, child turn, `handed off via launch` | | |
| 6.5 | caps held (launches, turns, cost) | | |
| 6.6 | subscription limit text | | `not reached`, or the four files |
| 7.1-7.2 | `full`: install, `sudo` allowed in `auto`, protected still denied | | |
| 7.3 | expiry: `refused` line, `WARNING:` (root only), sudo still works | | |
| 7.4 | revocation by `--sudo actions` | | |
| 8.1 | refused inside Claude Code (variable, ancestor); `--verify` allowed | | |
| 8.2 | `full` refused: hostname, machine id, mode, missing | | |
| 8.3 | `rack update` refused, `--check` allowed | | |
| 8.4 | foreign sudoers refused, `--force` replaces it | | |
| 9 | drift reported (3 lines, exit 1), repaired | | |
| R.1-R.2 | root updater: key, units, `--verify`, hardening | | |
| R.3 | only root runs `rack root-update`; hook denies it | | |
| R.4 | link, oversize, unknown field, old version refused; nothing changed | | |
| R.5 | signed update end to end: `.old`, restart, no job lost | | |
| R.6 | unsigned refused; an hour's backoff | | |
| 10 | uninstall, purge, nothing left | | |

Report on task #114, from the racking checkout, with `kb`:

```sh
kb comment 114 "Owner run on rtx (CachyOS), DATE, commit HASH, rack VERSION.
Done: sections ... run by the owner.
Checked: <one line per PASS row>.
Not checked: <each SKIP or not checked, and why>.
Failures: <each FAIL row with its step and the output, or none>."
```

Attach longer outputs (the results table, the rate-limit files of 6.6) to the task rather than pasting them into the comment.

---

## Known unverified items

This checklist was written from the code at commit `b9bf1e0` and **has not been run**. Each expected output is read from the source, not seen on a machine. In particular:

- **Outside rack's control**: the exact messages of `sudo`, `visudo -c`, `systemctl status`, `getent`, `useradd` and `userdel` depend on their versions on CachyOS. Each step quotes only rack's own text exactly.
- **systemd's `PATH`**: the `PATH` a system unit gets by default, and so where the child finds `claude`, is assumed to be `/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin` (or the merged-bin equivalent). The unit does not set one.
- **The disabled unit's text**: what `systemctl is-enabled` prints for a disabled unit, and so the text in brackets in the drift line of section 9.
- **The installer and sudo's configuration**: the installer does not check that `/etc/sudoers` includes `/etc/sudoers.d` (0.4) or that `secure_path` holds `/usr/local/bin` (0.5).
- **The daemon's `WARNING:` line**: under the system install it should never appear, since the daemon runs as `rack-worker` and cannot read the root-only drop-in. The docs say only root can read the file, so only `sudo rack mode show` and `sudo rack whoami` print it. 7.3 records what the journal shows.
- **The subscription's limit**: its text is unknown, and the daemon keeps no copy of it. 6.6 is the only way to capture it.
- **Inside a real Claude Code session**: the refusal in 8.1 is checked through `CLAUDECODE` and a process named `claude`. A real session is optional there, because of `sudo`'s password prompt.
- **The root updater** (section R): written from the code of task #131, never run on a real systemd. In particular whether `ProtectSystem=strict` with its `ReadWritePaths` lets `systemctl restart` reach systemd and lets the new `rack guide --refresh` write `/etc/rack`, and whether the path unit fires once per atomic rename of the request (it also fires when root removes the request; that run finds no request and says so).
- **The no-key lines of an install**: without `--update-key`, every `sudo rack install --system` now also prints `ok: run systemctl disable --now rack-update.path`, `ok: remove /etc/systemd/system/rack-update.path`, `ok: remove .../rack-update.service` and a `todo: no update key ...` note; the expected outputs of sections 1, 2 and 10 above predate them.
- **The child and `NoNewPrivileges`**: no step checks that a root action fails inside the unattended child under `actions`, or that the child can use `sudo` under `full`.
