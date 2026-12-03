# The SeptemberAI engine host

Files for the one AgentENV host that runs SeptemberAI's engines. The operator
runbook (publishing the engine template from its prebuilt image, what BAP does
per user, measurements) is `docs/engine-host.md` in septemberai/infrastructure.

- `config.toml`: the host's `$AENV_CONFIG_PATH`. Fill in each `REPLACE` value
  from Terraform; the server refuses to start until they are set.
- `aenv.service.d/september.conf`: a systemd drop-in for `aenv.service`.

## The server binary

The host runs this fork's `server`, built with **Rust 1.100.1**. The toolchain
is pinned in `rust-toolchain.toml` at the repository root, so `rustup` picks it
up for any cargo command run here.

```bash
cargo build --release --locked -p agentenv --bin server -p uvm-ublk-daemon --bin uvm-ublk-daemon
```

That builds `target/release/server` and `target/release/uvm-ublk-daemon` on a
Linux machine with `clang`, `libclang-dev`, `protobuf-compiler`, `pkg-config`,
`libssl-dev` and `cmake` installed. `make release` alone builds only `server`,
and the server needs the ublk daemon at `$AENV_HOME/ublk/uvm-ublk-daemon`.
Don't use `scripts/install.sh`: it installs upstream's release, which does not
have `[network.egress] always_allowed_cidrs`, and writes
`API_ADDR=127.0.0.1:8000` to `/etc/default/aenv`. The infrastructure repo's
`modules/engine-host/bootstrap.sh.tftpl` does this build and the host setup.

To build in a container instead, use the pinned image:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.100.1-bookworm bash -c 'apt-get update && apt-get install -y clang libclang-dev protobuf-compiler pkg-config libssl-dev cmake && cargo build --release --locked -p agentenv --bin server -p uvm-ublk-daemon --bin uvm-ublk-daemon'
```
