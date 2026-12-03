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

- **What.** The launch host's `config.toml` and a systemd drop-in for
  `aenv.service`. Configuration only: no code.
- **Upstream.** Not intended; it describes our deployment.

## Not changed, on purpose

- **Auto-resume on proxied requests.** Already in v0.2.6: a request through the
  proxy to a paused sandbox resumes it when the sandbox was created with
  `autoResume: {"enabled": true}`. BAP sets it per sandbox; the host config sets
  `auto_resume_min_sandbox_timeout_secs`.
- **Volumes.** Mounted after resume by envd, which is what a template launch
  needs. A new volume's root directory belongs to root; the engine template's
  `engine-activate` (run as root) hands it to the engine's user, so AgentENV
  needs no volume-ownership option.
