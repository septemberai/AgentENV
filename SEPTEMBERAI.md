# SeptemberAI fork of AgentENV

`septemberai/AgentENV` is a fork of [kvcache-ai/AgentENV](https://github.com/kvcache-ai/AgentENV).
The `launch-v1` branch starts at upstream `v0.2.6`. This file lists every way
the fork differs from that tag, so each change can be offered upstream or
replayed onto a newer release. Keep every change small, separate and listed here.

The fork is public. Keep secrets, account ids and real hostnames out of it.

## Changes

### 1. `[network.egress].always_allowed_cidrs`

- **Why.** A sandboxed engine must reach Citadel at a private VPC address.
  `always_denied_cidrs` rejects all of 10.0.0.0/8, and a sandbox's `allowOut`
  cannot override it. Removing 10.0.0.0/8 from the list would open the whole
  VPC; listing its complement by hand is error-prone.
- **What.** A list of exceptions to `always_denied_cidrs`. Traffic to an
  exempted range is first judged by the sandbox's own egress policy (its
  `denyOut` and deny-by-default still apply), then accepted instead of
  falling through to the node-level reject. AgentENV's internal networks stay
  denied without exception, in both the iptables chain and the domain-allow
  check.
- **Where.** `src/cfg/network.rs`, `src/sandbox/network/policy.rs` (with unit
  tests), `config/default.toml`, `docs/src/configuration/reference.md`,
  `docs/src/concepts/sandboxes/networking.md`.
- **Upstream.** Suitable as is: it is off by default and changes nothing when
  unset.

### 2. `deploy/september/`: config for one engine host

- **What.** The launch host's `config.toml`, a systemd drop-in for
  `aenv.service`, and a README on building and installing this fork's
  `server`. Configuration only: no code.
- **Upstream.** Not intended; it describes our deployment.

### 3. Rust 1.100.1

- **What.** `rust-toolchain.toml` pins the channel to `1.100.1` instead of
  `stable`, and `deploy/docker/Dockerfile.agentenv` builds from
  `rust:1.100.1-bookworm` instead of `rust:1-bookworm`. Every SeptemberAI
  service runs on a pinned, current runtime; a moving `stable` would let two
  builds of the same commit differ.
- **Upstream.** Not intended as is; upstream may prefer `stable`.

### 4. Volumes of lost sandboxes are recovered at startup

- **Why.** Upstream keeps no record of a running sandbox. If the server stops
  suddenly, each awake engine's volume stays reserved by a sandbox that no
  longer exists, so a replacement engine is refused with 409 forever, and
  whatever the engine wrote since its last pause sits in a work directory that
  nothing reads again. Firecracker also outlives the server
  (`KillMode=process`).
- **What.** Before the API listens, the server kills leftover Firecracker
  processes, seals each lost engine's last writes into its volume, publishes the
  volume and releases it. If anything does not add up, the volume stays reserved
  with its files in place and recovery is retried every 30 seconds. The engine
  itself is not restored: BAP creates a new one on the same volume.
- **Where.** `src/volume/recovery.rs` (with unit tests),
  `src/sandbox/firecracker/leftovers.rs` (with unit tests), `src/bin/server.rs`,
  and the drive directory name shared through `src/types/extra_drive.rs`.
  Documented in `docs/src/internals/architecture.md`, "Restart after a crash".
- **On the host.** Never clear `/var/lib/aenv/firecracker-work` by hand after a
  crash: it holds the only copy of the latest writes.
- **Upstream.** Suitable. On a cluster it only touches volumes whose files are
  on the node.

### 5. `tap0` belongs to the server's user

- **Why.** Each sandbox's `tap0` was created without an owner. Firecracker runs
  as the server's user with no capabilities, and the launch host's kernel
  (7.0.0-1021-aws) refuses it a tap without an owner, so no VM could start
  ("Open tap device failed ... Operation not permitted").
- **What.** `ip tuntap add` now passes the server's effective user id as `user`.
- **Where.** `src/sandbox/network/slot.rs`, the only place that creates a tap.
- **Upstream.** Suitable as is.

## Not changed, on purpose

- **Auto-resume on proxied requests.** Already in v0.2.6: a request through the
  proxy to a paused sandbox resumes it when the sandbox was created with
  `autoResume: {"enabled": true}`. BAP sets it per sandbox; the host config sets
  `auto_resume_min_sandbox_timeout_secs`.
- **Volumes.** envd mounts a sandbox's volumes after resume, and a new
  volume's root directory belongs to root. The engine image's `/init` (PID 1,
  running as root) waits until `/data` is a mount point, then hands it to uid
  1000 with mode 0700. So AgentENV needs no volume-ownership option.
- **Activation.** BAP activates each engine with one plain HTTP POST through
  the sandbox proxy (`8000-<sandboxID>.<domain>`). It uses no SDK and runs no
  envd command.

## Answers for the host (Terraform)

Read from the code at v0.2.6 plus change 1. Paths are relative to the repo root.

**a. API port.** `API_ADDR` defaults to `0.0.0.0:8000`
(`src/bin/server.rs:86`); the server binds one TCP listener on it
(`src/bin/server.rs:210`). The API and the sandbox proxy share that port: one
router serves both, and a middleware sends a request to the proxy when its
`Host` is `<port>-<sandboxID>.<domain>` for a domain in
`[sandbox_proxy].domains`, when its path starts with `/proxy/`, or when it
carries the routing headers (`src/api/server.rs:35-47`,
`src/api/proxy.rs:173-186`, `src/api/proxy.rs:201-235`,
`src/api/proxy.rs:336`). Two consequences:
- `scripts/install.sh:290` writes `API_ADDR="127.0.0.1:8000"` to
  `/etc/default/aenv`, and the unit loads it with `EnvironmentFile=`
  (`scripts/install.sh:367`). systemd lets `EnvironmentFile=` override
  `Environment=`, so the drop-in cannot set `API_ADDR`; set it in
  `/etc/default/aenv` (`deploy/september/aenv.service.d/september.conf`).
- Proxied traffic to a port other than envd's is allowed only if the sandbox
  has `network.allowPublicTraffic` (default `true`,
  `src/api/impls/sandbox.rs:687-689`) or the request carries
  `e2b-traffic-access-token` (`src/api/impls/auth.rs:120-125`). `X-API-Key` is
  not needed on proxied requests and is stripped before forwarding
  (`src/api/impls/auth.rs:94-96`). `/health` and `/metrics` need no key
  (`src/api/impls/auth.rs:54`).

**b. autoResume.** Per sandbox, in the create body: `NewSandbox.autoResume`
(`src/api/openapi.yml:667`) of type `SandboxAutoResumeConfig`
(`src/api/openapi.yml:363-370`). Shape: `"autoResume": {"enabled": true}`.
`enabled` is required inside the object; leaving `autoResume` out means off
(`src/api/openapi.yml:358-361`; `src/api/impls/sandbox.rs:897`,
`body.auto_resume.as_ref().is_some_and(|cfg| cfg.enabled)`). There is no
`lifecycle.autoResume` input: `lifecycle` is only in the sandbox-info response
(`src/api/openapi.yml:379-390`). `POST /v2/sandboxes` takes the same field
(`src/api/openapi.yml:716`, `src/api/impls/sandbox.rs:1092`). Related:
`autoPause` defaults to `true` (pause on timeout, `src/api/openapi.yml:663-666`,
`src/api/impls/sandbox.rs:893-896`), `timeout` defaults to 15 s
(`src/api/openapi.yml:657-663`), and a proxied request that resumes a sandbox
extends its timeout to at least `auto_resume_min_sandbox_timeout_secs`
(`src/api/proxy.rs:121-130`, `src/api/proxy.rs:801`). `POST /sandboxes` is
marked deprecated in the spec in favour of `/v2/sandboxes`, but still served.

**c. `make release`.** Runs `cargo build --release` at the workspace root
(`Makefile:82-83`). The root `Cargo.toml` has no `default-members`, so this
builds only the root package `agentenv`: `target/release/server` and
`target/release/aenv-snapshot-image` (`src/bin/`). It does not build the `aenv`
CLI (`make build-aenv-release`, `Makefile:97-98`) or `uvm-ublk-daemon`.
`scripts/install.sh` does not use local builds: it downloads the latest
release of `kvcache-ai/AgentENV` from GitHub (`scripts/install.sh:32`,
`:76`, `:202`, `:225`) and installs its `server` to `/usr/local/bin/server`
and its `uvm-ublk-daemon` to `/var/lib/aenv/ublk/` (`scripts/install.sh:230-231`).
The upstream release builds the server with
`cargo build --profile dist -p agentenv --bin server -p uvm-ublk-daemon`
(`.github/workflows/release.yml:157`). So: run install.sh for the CLI,
deps, ublk daemon and unit, then replace `/usr/local/bin/server` with this
fork's `server` (built on Linux, e.g. `cargo build --release -p agentenv --bin
server`), or `always_allowed_cidrs` has no effect. A re-run of install.sh puts
the upstream server back.

**d. `credential_process`.** Supported in `[backend.oss]`
(`src/cfg.rs:469-470`, alias `credentialProcess`). It cannot be combined with
static keys (`crates/object-store-operator/src/auth.rs:132-141`). The command
is split argv-style with no shell (`auth.rs:254-304`), run with a timeout, and
its stdout parsed as JSON (`auth.rs:196-245`). Accepted fields
(`auth.rs:46-77`): `AccessKeyId`, `SecretAccessKey` (or `AccessKeySecret`),
optional `SessionToken` (or `SecurityToken`), optional `Expiration` in RFC 3339
(`auth.rs:306-316`); `Version` is ignored. That is the AWS `credential_process`
shape, which `aws configure export-credentials --format process` prints (a unit
test uses exactly that shape, `auth.rs:471`). The same command is also handed to
the overlaybd runtime as `credentialProcess` (`src/deps/mod.rs:905-910`).

**e. List and pause.** Both exist, and both take `X-API-Key: <key>`
(`src/api/openapi.yml` `ApiKeyAuth`; checked in
`src/api/impls/auth.rs:13`, `:24-27`, `:59-79`).
- `GET /sandboxes` (`src/api/openapi.yml:1744`, deprecated): optional
  `?metadata=` filter; returns 200 with a JSON array of `ListedSandbox`
  (`src/api/openapi.yml:588-638`: `templateID`, `sandboxID`, `clientID`,
  `startedAt`, `endAt`, `cpuCount`, `memoryMB`, `diskSizeMB`, `state`,
  `envdVersion`, optional `alias`, `metadata`, `volumeMounts`). It lists
  running sandboxes only (`src/api/impls/sandbox.rs:1298-1300`). To see
  paused ones use `GET /v2/sandboxes?state=paused` (`src/api/openapi.yml:1987`).
- `POST /sandboxes/{sandboxID}/pause` (`src/api/openapi.yml:2223-2246`): no
  body; 204 with no body on success, 404 if unknown, 409 if it is not in a
  pausable state, 401, 500 (`src/api/impls/sandbox.rs:1927-1962`).
