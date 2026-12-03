# The SeptemberAI engine host

Files for the one AgentENV host that runs SeptemberAI's engines. The engine
side of the runbook is `docs/agentenv.md` in septemberai/engine.

- `config.toml`: the host's `$AENV_CONFIG_PATH`. Fill in each `REPLACE` value
  from Terraform; the server refuses to start until they are set.
- `aenv.service.d/september.conf`: a systemd drop-in for `aenv.service`.

## The server binary

The host runs this fork's `server`, built with **Rust 1.100.1**. The toolchain
is pinned in `rust-toolchain.toml` at the repository root, so `rustup` picks it
up for any cargo command run here.

```bash
make release
```

That builds `target/release/server` (and `target/release/aenv-snapshot-image`)
on a Linux machine with `clang`, `protobuf-compiler`, `pkg-config`,
`libssl-dev` and `cmake` installed. `scripts/install.sh` installs upstream's
release instead, which does not have `[network.egress] always_allowed_cidrs`,
so after every run of install.sh put this build in place:

```bash
sudo install -m 0755 target/release/server /usr/local/bin/server
```

To build in a container instead, use the pinned image:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.100.1-bookworm bash -c 'apt-get update && apt-get install -y clang libclang-dev protobuf-compiler pkg-config libssl-dev cmake && make release'
```
