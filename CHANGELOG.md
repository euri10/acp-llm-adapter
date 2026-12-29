# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).


## [Unreleased]

## [0.11.1](https://github.com/euri10/acp-llm-adapter/compare/v0.11.0...v0.11.1) - 2026-12-29

### Other

- *(beads)* close the live proxy reaping issue after maintainer confirmation

## [0.11.0](https://github.com/euri10/acp-llm-adapter/compare/v0.10.5...v0.11.0) - 2026-12-29

### Fixed

- Cancel a pending restore when the session changes during MCP setup. This
  keeps newer prompts and settings intact and prevents a deleted session
  from reappearing.
- Stop the turn when the latest tool calls and results cannot fit in the
  next model request. The full results stay in session history.
- Discard unfinished tool calls on a token limit or refusal so the session
  can be reloaded and continued.
- Reject ambiguous MCP tool names during session creation and restore.
- Include command exit status before output from both local and editor
  terminals, even when the output is truncated.

### Tests

- Check saved session titles and the full approved edit preview in agentic.nvim.

## [0.10.5](https://github.com/euri10/acp-llm-adapter/compare/v0.10.4...v0.10.5) - 2026-12-29

### Added

- *(acp)* correlate each bulk read with its final source check
- *(acp)* analyze explicit whole-file reads with bounded fallback
- *(acp)* enforce reader file and directory exclusions on confined reads
- *(acp)* delegate approved local reads before Model consumption

### Fixed

- *(acp)* preserve v2 usage updates with SDK 5.9.0
- *(acp)* recheck the original local read after delegation

### Other

- *(cc-connect)* verify session restore and thought display on stable 1.5.5
- Merge pull request #128 from euri10/dependabot/cargo/agent-client-protocol-5.9.0
- Merge pull request #135 from euri10/dependabot/cargo/rmcp-3.15.0
- Merge pull request #134 from euri10/dependabot/cargo/tracing-subscriber-0.3.24
- Merge pull request #132 from euri10/dependabot/cargo/tracing-0.1.45
- *(deps)* bump rmcp from 3.12.1 to 3.15.0
- *(deps)* bump tracing-subscriber from 0.3.23 to 0.3.24
- *(deps)* bump tracing from 0.1.44 to 0.1.45
- *(deps)* bump tokio from 1.54.1 to 1.54.2
- *(deps)* bump agent-client-protocol from 5.7.0 to 5.9.0

## [0.10.4](https://github.com/euri10/acp-llm-adapter/compare/v0.10.3...v0.10.4) - 2026-12-14

### Fixed

- *(deps)* replace yanked Serde packages with 1.0.230
- *(deps)* preserve the completion retry limit with SSE 0.5
- *(proxy)* reap exited descendants during live Linux sessions

### Other

- Merge pull request #127 from euri10/fix/serde-lock-1.0.230
- Merge pull request #119 from euri10/dependabot/cargo/sse-reqwest-client-0.5.0
- Merge pull request #121 from euri10/dependabot/cargo/rmcp-3.12.1
- Merge remote-tracking branch 'origin/main' into fix/sse-retry-0.5
- Merge branch 'main' into dependabot/cargo/agent-client-protocol-5.7.0
- Merge branch 'main' into dependabot/cargo/rmcp-3.12.1
- Merge pull request #120 from euri10/dependabot/cargo/http-1.6.0
- *(deps)* bump agent-client-protocol from 5.6.1 to 5.7.0
- *(deps)* bump serde_json from 1.0.154 to 1.0.157
- *(deps)* bump rmcp from 3.12.0 to 3.12.1
- *(deps)* bump http from 1.5.0 to 1.6.0
- *(deps)* bump sse-reqwest-client from 0.4.0 to 0.5.0

## [0.10.3](https://github.com/euri10/acp-llm-adapter/compare/v0.10.2...v0.10.3) - 2026-12-03

### Fixed

- *(deps)* upgrade agent-client-protocol to 5.6.1
- *(deps)* bump yanked pin-project-lite to 0.2.19
- *(pricing)* refresh Groq gpt-oss rates

### Other

- Merge pull request #111 from euri10/dependabot/cargo/ignore-0.4.35
- Merge pull request #112 from euri10/dependabot/cargo/globset-0.4.22
- Merge pull request #114 from euri10/dependabot/cargo/rmcp-3.12.0
- *(deps)* bump clap from 4.6.9 to 4.6.10
- *(deps)* bump rmcp from 3.11.0 to 3.12.0
- *(deps)* bump globset from 0.4.21 to 0.4.22
- *(deps)* bump ignore from 0.4.34 to 0.4.35
- *(deps)* bump actions/setup-node from 6 to 7

## [0.10.2](https://github.com/euri10/acp-llm-adapter/compare/v0.10.1...v0.10.2) - 2026-11-24

### Fixed

- *(pricing)* refresh DeepSeek rates with peak windows
- *(plan)* require consent to exit
- *(session)* keep MCP secrets out of state
- *(audit)* ignore unmaintained chrono pulled in by rmcp
- *(deps)* bump url to 2.5.9 for RUSTSEC-2026-0592
- *(deps)* bump quinn-proto and quinn-udp for audit

### Other

- fix release and client drift
- *(beads)* reality check 2026-11-24 bridge and decisions
- *(beads)* close daa-ckzh after live audit run
- Merge pull request #108 from euri10/dependabot/cargo/clap-4.6.9
- *(deps)* bump agent-client-protocol from 5.1.0 to 5.4.0
- *(deps)* bump clap from 4.6.7 to 4.6.9
- Merge pull request #105 from euri10/dependabot/cargo/uuid-1.29.3
- *(deps)* bump uuid from 1.29.2 to 1.29.3
- *(deps)* bump rmcp from 3.9.0 to 3.11.0
- Merge pull request #98 from euri10/dependabot/cargo/uuid-1.29.2
- Merge pull request #99 from euri10/dependabot/cargo/agent-client-protocol-5.1.0
- *(deps)* bump agent-client-protocol from 5.0.0 to 5.1.0
- *(deps)* bump uuid from 1.29.1 to 1.29.2

## [0.10.1](https://github.com/euri10/acp-llm-adapter/compare/v0.10.0...v0.10.1) - 2026-11-11

### Fixed

- *(ci)* stop failed plugin checkout setup
- *(acp)* migrate to SDK 5
- *(tests)* reap editor-check children
- *(release)* own container creation and cleanup
- *(release)* reap timed-out version probes

### Other

- *(beads)* checkpoint local tracker updates
- *(beads)* close editor fetch failure
- *(beads)* record dependency CI outcomes
- Merge remote-tracking branch 'origin/main' into fix/acp-sdk5-nov11
- Merge remote-tracking branch 'origin/main' into fix/acp-sdk5-nov11
- Merge remote-tracking branch 'origin/main' into fix/dependabot-nov11
- *(deps)* bump uuid from 1.29.0 to 1.29.1
- *(deps)* bump rmcp from 3.8.0 to 3.9.0
- *(deps)* bump agent-client-protocol from 3.6.0 to 5.0.0
- *(beads)* checkpoint marketing rollout
- verify CodeCompanion release setup
- link the tested ACP pilot recipes
- *(beads)* record marketing pilot evidence
- add verified binary installation path
- publish verified Linux release binaries
- record live agentic.nvim pilot
- reap agentic smoke adapter on exit
- add tested agentic.nvim pilot recipe
- add tested cc-connect pilot recipe
- *(beads)* sync acceptance and marketing plan

## [0.10.0](https://github.com/euri10/acp-llm-adapter/compare/v0.9.6...v0.10.0) - 2026-11-06

### Added

- *(acp)* enable v2 negotiation by default
- *(acp)* complete v2 tools and session setup

### Fixed

- *(acp)* [**breaking**] preserve replayed tool outcomes
- *(acp)* adapt commands to schema 1.13

### Other

- *(acp)* record real-editor v2 QA
- *(beads)* close dependency update work
- Merge remote-tracking branch 'origin/main' into deps/acp-3.6-compat
- Merge pull request #92 from euri10/dependabot/cargo/rmcp-3.8.0
- Merge pull request #91 from euri10/dependabot/cargo/globset-0.4.21
- Merge pull request #90 from euri10/dependabot/cargo/ignore-0.4.34
- *(deps)* bump agent-client-protocol from 3.5.0 to 3.6.0
- *(deps)* bump rmcp from 3.7.0 to 3.8.0
- *(deps)* bump globset from 0.4.20 to 0.4.21
- *(deps)* bump ignore from 0.4.33 to 0.4.34
- *(deps)* bump rustix from 1.1.5 to 1.1.6

### Added
- Enable ACP v1 and experimental v2 negotiation by default; retain `--no-default-features` for v1-only builds. Existing editor configurations stay unchanged.
- ACP v2 permission-wait states, structured command subjects, and renderable file-edit previews/results.
- ACP v2 stdio/HTTP MCP and additional directories, with fresh configuration on resume and no persisted MCP credentials in v2 session metadata.

### Testing
- Verify unchanged LouiseLM and CodeCompanion configurations against the default dual-protocol router, with explicit v1-only fallback checks. Real-editor v2 validation remains a non-blocking follow-up (`daa-ltct`), not a claimed pass.

### Fixed
- Return v2's unknown-session error without changing v1 responses; ignore inactive-session cancellation.

## [0.9.6](https://github.com/euri10/acp-llm-adapter/compare/v0.9.5...v0.9.6) - 2026-10-28

### Fixed

- *(deps)* update vulnerable TLS and Tokio

### Other

- *(beads)* close verified Tokio fixture fix
- consume model fixture requests before close
- Merge branch 'main' into dependabot/cargo/tokio-1.54.1
- *(beads)* close verified dependency upgrades
- record ACP v2 editor adoption checkpoint
- Merge pull request #83 from euri10/dependabot/cargo/agent-client-protocol-3.5.0
- Merge branch 'main' into dependabot/cargo/agent-client-protocol-3.5.0
- Merge branch 'main' into dependabot/cargo/uuid-1.29.0
- *(beads)* track dependency upgrade follow-ups
- *(deps)* bump rmcp from 3.5.1 to 3.7.0
- *(deps)* bump tokio from 1.53.3 to 1.54.1
- *(deps)* bump uuid from 1.28.0 to 1.29.0
- *(deps)* bump agent-client-protocol from 3.3.0 to 3.5.0

### Fixed

- Update TLS and Tokio dependencies to address RUSTSEC-2026-0382,
  RUSTSEC-2026-0383, and RUSTSEC-2026-0386.
- Make model-discovery test fixtures consume requests before closing connections,
  allowing the Tokio 1.54.1 upgrade to pass reliably.

## [0.9.5](https://github.com/euri10/acp-llm-adapter/compare/v0.9.4...v0.9.5) - 2026-10-15

### Fixed

- *(deps)* update vulnerable TLS dependencies

### Other

- Merge pull request #76 from euri10/dependabot/cargo/uuid-1.28.0
- Merge pull request #79 from euri10/dependabot/cargo/serde_json-1.0.154
- *(deps)* bump uuid from 1.27.0 to 1.28.0
- *(deps)* bump tokio-util from 0.7.19 to 0.7.20
- *(deps)* bump serde_json from 1.0.151 to 1.0.154
- close verified dependency audit bug
- document max output tokens and the v2 probe module
- drive permission and edit-preview turns in editor snippet checks
- file reality-check gaps for editor tool turns and docs
- record verified 0.9.4 release

## [0.9.4](https://github.com/euri10/acp-llm-adapter/compare/v0.9.3...v0.9.4) - 2026-10-11

### Added

- add v2 config options and local tools to the protocol-v2 probe
- implement the ACP v2 session baseline behind protocol-v2
- route ACP v2 connections behind the protocol-v2 feature
- report prompt admission from the turn loop

### Other

- park the ACP v2 probe with recorded promotion triggers
- record the ACP v2 probe and test it with the SDK v2 client
- *(deps)* upgrade agent-client-protocol to 3.3.0
- plan ACP v2 probe and define prompt admission
- show LouiseLM 0.3.0 edit review in README
- show permission diff previews in Zed and CodeCompanion shots
- record verified 0.9.3 release

## [0.9.3](https://github.com/euri10/acp-llm-adapter/compare/v0.9.2...v0.9.3) - 2026-10-09

### Added

- preview file edits in permission requests

### Other

- track README screenshot refresh for diff previews
- record verified 0.9.2 release

## [0.9.2](https://github.com/euri10/acp-llm-adapter/compare/v0.9.1...v0.9.2) - 2026-10-09

### Fixed

- *(ci)* refetch editor plugins pruned by rust-cache

### Other

- close editor-snippets cache bug
- name euri10 as copyright holder
- license under MIT
- rewrite README around tested editor setup
- *(deps)* remove unused Renovate config
- record verified 0.9.1 release

## [0.9.1](https://github.com/euri10/acp-llm-adapter/compare/v0.9.0...v0.9.1) - 2026-10-08

### Changed

- **Breaking for Rust library integrations:** upgrade the ACP SDK to 3.1.0. Public `AdapterError` conversions use the updated ACP error type; integrations that depend directly on an older ACP SDK must align that dependency. The adapter continues to speak stable ACP v1 ([#66](https://github.com/euri10/acp-llm-adapter/pull/66)).
- Upgrade rmcp to 3.5.1 and retain the existing MCP transport, permission, and cancellation behavior ([#51](https://github.com/euri10/acp-llm-adapter/pull/51)).
- Use Rust 1.99 for release automation; development, CI, and the tested MSRV remain on Rust 1.95 ([#63](https://github.com/euri10/acp-llm-adapter/pull/63)).

### Fixed

- Preserve the dev harness's child-agent launch with the ACP SDK's explicit process feature.
- *(ci)* reject lockfile rewrites
- close reality-check execution gaps
- *(deps)* update Tokio and repair Dependabot ([#65](https://github.com/euri10/acp-llm-adapter/pull/65))
- *(deps)* update rust crate uuid to ^1.27.0 ([#64](https://github.com/euri10/acp-llm-adapter/pull/64))
- *(deps)* update rust crate thiserror to ^2.0.21 ([#62](https://github.com/euri10/acp-llm-adapter/pull/62))
- register shutdown signals before discovery ([#68](https://github.com/euri10/acp-llm-adapter/pull/68))
- close agent execution and lifecycle gaps

## [0.9.0](https://github.com/euri10/acp-llm-adapter/compare/v0.8.0...v0.9.0) - 2026-10-08

### Added

- *(session)* enforce bounded tool-less readers

### Fixed

- *(mcp)* implement legacy SSE transport
- harden agent execution and file authority
- *(llm)* [**breaking**] reject overflowing usage counters
- *(llm)* bound streamed tool-call indices
- *(llm)* enforce completion replay policy
- *(acp)* sanitize editor-visible errors
- *(logsink)* redact ACP content and raw text
- *(mcp)* enforce approval and cancellation
- *(logsink)* [**breaking**] never evict logs another writer asked to keep
- *(session)* persist prompts before provider calls

### Other

- *(deps)* switch to Dependabot
- isolate agent core from ACP
- *(beads)* accept MCP approval QA
- *(beads)* correct MCP QA status
- *(beads)* record MCP confirmation
- *(beads)* close shared log retention bug
- *(beads)* file shared log retention pruning bug

## [0.8.0](https://github.com/euri10/acp-llm-adapter/compare/v0.7.6...v0.8.0) - 2026-09-21

### Added

- *(llm)* [**breaking**] use discovered context windows
- *(llm)* [**breaking**] add Groq as a first-class backend

### Fixed

- *(llm)* route the model fetch through the resolved base URL
- *(llm)* correct Groq rates against the published tables
- *(deps)* update rust crate rustix to 1.1.5 ([#60](https://github.com/euri10/acp-llm-adapter/pull/60))
- *(deps)* update rust crate clap to ^4.6.7 ([#58](https://github.com/euri10/acp-llm-adapter/pull/58))
- *(deps)* bump rustls to 0.23.45 to fix RUSTSEC-2026-0285

### Other

- *(beads)* close LLM_BASE_URL desync bug
- *(agents)* require provider constants be fetched, not recalled
- *(beads)* close groq backend issue
- *(beads)* file LLM_BASE_URL model-fetch desync

## [0.7.6](https://github.com/euri10/acp-llm-adapter/compare/v0.7.5...v0.7.6) - 2026-09-12

### Added

- *(acp)* report a tool call in progress when its work actually starts
- *(mock)* emit tool calls, and stop leaking commands on disconnect

### Fixed

- *(deps)* patch out the audit's unsound and yanked findings
- *(tools)* kill the command's process group on cancellation
- *(tests)* compare payloads, not timestamps, in the redaction wiring test
- *(tools)* honour cancellation when running a command in-process
- *(ci)* run the same cargo test command the docs prescribe
- *(tests)* do not count an unreaped process as alive
- *(tests)* name fixture binaries exactly instead of scanning deps/
- *(proxy)* reap Agents when the client dies

### Other

- *(serve)* cover what an editor sees during a tool call
- *(beads)* record the correct issue id for 6cd2d4e
- *(audit)* notify on advisories on a schedule, don't block on them
- *(beads)* file the two serve-level coverage gaps
- *(testing)* name the assertion mistake behind four failures
- *(logsink)* pin the redaction policy instead of reading the shell
- *(agents)* restructure AGENTS.md as a routing contract
- *(beads)* ignore dot-joined vacuum migration-state sidecar

## [0.7.5](https://github.com/euri10/acp-llm-adapter/compare/v0.7.4...v0.7.5) - 2026-09-12

### Added

- *(logsink)* allow retention bounds to be disabled

### Fixed

- *(deps)* update rust crate reqwest to 0.13.5 ([#55](https://github.com/euri10/acp-llm-adapter/pull/55))
- *(deps)* update rust crate uuid to ^1.26.1 ([#56](https://github.com/euri10/acp-llm-adapter/pull/56))
- *(beads)* untrack fsqlite namespace sidecars that gate every DB open
- acp-proxy hangs when its stdin stays open past the wrapped agent's exit (daa-yrsj)
- derive title from final text (daa-eobg)
- *(deps)* update rust crate uuid to ^1.26.0 ([#54](https://github.com/euri10/acp-llm-adapter/pull/54))
- *(deps)* update rust crate blocking to ^1.7.0 ([#52](https://github.com/euri10/acp-llm-adapter/pull/52))

### Other

- *(beads)* close daa-86y9, moved to louiselm-l9w7
- *(beads)* record AGENTS design question

## [0.7.4](https://github.com/euri10/acp-llm-adapter/compare/v0.7.3...v0.7.4) - 2026-08-23

### Fixed

- *(deps)* update rust crate sse-reqwest-client to 0.4.0 ([#48](https://github.com/euri10/acp-llm-adapter/pull/48))
- *(deps)* update rust crate tokio to ^1.53.1 ([#49](https://github.com/euri10/acp-llm-adapter/pull/49))
- *(deps)* update rust crate serde_json to ^1.0.151 ([#46](https://github.com/euri10/acp-llm-adapter/pull/46))
- *(deps)* update rust crate tokio-util to ^0.7.19 ([#47](https://github.com/euri10/acp-llm-adapter/pull/47))
- *(deps)* update rust crate serde to ^1.0.229 ([#44](https://github.com/euri10/acp-llm-adapter/pull/44))
- *(deps)* update rust crate futures-util to ^0.3.34 ([#43](https://github.com/euri10/acp-llm-adapter/pull/43))
- *(deps)* reset renovate dependency tracking

### Other

- restore renovate configuration
- re-enable renovate dashboard

## [0.7.3](https://github.com/euri10/acp-llm-adapter/compare/v0.7.2...v0.7.3) - 2026-08-22

### Added

- *(logsink)* add ACP_LOG_UNREDACTED opt-out for local debugging
- *(acp)* expose session log paths
- *(logging)* route tracing events by session
- *(tracing)* scope events to ACP sessions
- *(usage)* report DeepSeek session cost
- *(logging)* bound and redact shared sink
- *(logging)* log serve ACP frames
- *(logging)* add proxy and session logs

### Fixed

- *(deps)* update rust crate clap to ^4.6.6 ([#36](https://github.com/euri10/acp-llm-adapter/pull/36))
- *(deps)* update rust crate globset to ^0.4.20 ([#37](https://github.com/euri10/acp-llm-adapter/pull/37))
- *(deps)* update rust crate ignore to ^0.4.33 ([#38](https://github.com/euri10/acp-llm-adapter/pull/38))
- *(deps)* update rust crate thiserror to ^2.0.20 ([#39](https://github.com/euri10/acp-llm-adapter/pull/39))
- *(deps)* update rust crate uuid to ^1.25.0 ([#41](https://github.com/euri10/acp-llm-adapter/pull/41))
- *(test)* remove main_returns_successful_exit_code test
- *(session)* honor cwd in persisted listing
- *(session)* record cwd filter bug
- report accurate context windows from explicit model table (daa-qej)
- stop debug wrapper from logging LLM request bodies (daa-4hf)
- *(deps)* update rust crate thiserror to ^2.0.19 ([#33](https://github.com/euri10/acp-llm-adapter/pull/33))
- *(deps)* update rust crate ignore to ^0.4.32 ([#32](https://github.com/euri10/acp-llm-adapter/pull/32))
- *(deps)* update rust crate clap to ^4.6.5 ([#34](https://github.com/euri10/acp-llm-adapter/pull/34))
- *(deps)* update rust crate http to ^1.5.0 ([#35](https://github.com/euri10/acp-llm-adapter/pull/35))

### Other

- *(deps)* update dependency rust to 1.98 ([#40](https://github.com/euri10/acp-llm-adapter/pull/40))
- *(acp-proxy)* require -- separator before agent command
- *(beads)* close logging feature
- *(logging)* remove legacy wrapper
- *(beads)* close session filter bug
- ignore local artifacts
- add CodeCompanion repro (daa-5op)

### Added

- `ACP_LOG_UNREDACTED` opts out of the always-on redaction of prompts, messages, and tool arguments in `ACP_LOG`/`acp-proxy` logs, for local debugging where the real content is what you're chasing

### Fixed

- stop the legacy debug wrapper from enabling `llm=trace` request-body logging by default; default to `debug` and never write LLM request bodies to the log (only their serialized byte size at trace)
- report accurate context windows from an explicit model table (`deepseek-v4-pro`/`deepseek-v4-flash` 1M, `glm-4.6` 128K) instead of silently asserting 1M for every unknown model; unknown models no longer emit a misleading `usage_update`

## [0.7.2](https://github.com/euri10/acp-llm-adapter/compare/v0.7.1...v0.7.2) - 2026-07-17

### Added

- genericize LLM backend env vars (DEEPSEEK_API_KEY → LLM_API_KEY)

### Other

- update RUST_LOG module

## [0.7.1](https://github.com/euri10/acp-llm-adapter/compare/v0.7.0...v0.7.1) - 2026-07-17

### Added

- require backend and enable MCP SSE

### Fixed

- rename debug log dir from codecompanion-acp to acp-llm-adapter

## [0.7.0] - 2026-07-16

### Added
- Multi-provider support: `--backend deepseek|glm|mock` CLI flag
- Dynamic model discovery via `GET /models` endpoint
- `AdapterState::available_models` with startup fetch

### Changed
- **Breaking:** Renamed crate from `deepseek-acp-adapter` to `acp-llm-adapter`
- **Breaking:** Module `deepseek` → `llm`; `DeepSeekClient` → `ChatClient`; `DeepSeekConfig` → `ChatConfig`; `DeepSeekError` → `ChatError`
- **Breaking:** `AdapterError::DeepSeek` → `AdapterError::Llm`
- **Breaking:** Session persistence dir renamed from `deepseek-acp-adapter` to `acp-llm-adapter`
- `initial_model_from_env()` replaced by `initial_model(fallback)` that checks `DEEPSEEK_MODEL` + `GLM_MODEL`
- Model functions (`model_select_options`, `is_known_model`, `validate_session_model`) use dynamic lists instead of hardcoded constants

## [0.6.0](https://github.com/euri10/acp-llm-adapter/compare/v0.5.4...v0.6.0) - 2026-07-16

### Other

- update Cargo.toml dependencies

## [0.5.4](https://github.com/euri10/acp-llm-adapter/compare/v0.5.3...v0.5.4) - 2026-07-16

### Added

- switch to caret deps + add Renovate config for automated upgrades
- upgrade agent-client-protocol
- add plan exit transition (daa-h3s)
- enforce plan mode in turns
- add plan session mode

### Fixed

- fix rmcp 2.2 api break
- *(deps)* update rust crate http to ^1.4.2 ([#16](https://github.com/euri10/acp-llm-adapter/pull/16))
- *(deps)* update rust crate grep to ^0.4.1 ([#22](https://github.com/euri10/acp-llm-adapter/pull/22))
- *(deps)* update rust crate thiserror to ^2.0.18 ([#19](https://github.com/euri10/acp-llm-adapter/pull/19))
- *(deps)* update rust crate ignore to ^0.4.29 ([#17](https://github.com/euri10/acp-llm-adapter/pull/17))
- *(deps)* update rust crate uuid to ^1.24.0 ([#20](https://github.com/euri10/acp-llm-adapter/pull/20))
- *(deps)* update rust crate rmcp to ^1.8.0 ([#18](https://github.com/euri10/acp-llm-adapter/pull/18))
- *(deps)* update rust crate globset to ^0.4.19 ([#15](https://github.com/euri10/acp-llm-adapter/pull/15))
- *(deps)* update rust crate clap to ^4.6.2 ([#14](https://github.com/euri10/acp-llm-adapter/pull/14))

### Other

- fix reqwest upgrade
- *(ci)* fix upgrade
- *(deps)* update dependency rust to 1.97 ([#21](https://github.com/euri10/acp-llm-adapter/pull/21))
- *(deps)* update actions/checkout action to v7 ([#24](https://github.com/euri10/acp-llm-adapter/pull/24))
- *(deps)* update rust crate axum to ^0.8.9 ([#13](https://github.com/euri10/acp-llm-adapter/pull/13))
- cover plan mode transition

## [0.5.3](https://github.com/euri10/acp-llm-adapter/compare/v0.5.2...v0.5.3) - 2026-07-16

### Fixed

- byte-cap grep/read_file tool output to bound history (daa-8q1)
- sanitize conversation before DeepSeek send to avoid 400 (daa-rts)
- reduce message budget and improve size estimation to avoid 400 errors

### Other

- DeepSeek 400 Bad Request regression fixed (daa-gvo)
- DeepSeek API 400 Bad Request regression (daa-gvo)

## [0.5.2](https://github.com/euri10/acp-llm-adapter/compare/v0.5.1...v0.5.2) - 2026-07-15

### Added

- expose max_tokens as a session config option (daa-hna)
- implement message filtering to respect CloudFront payload limit

### Fixed

- resolve cargo audit vulnerabilities
- stop history truncation collapsing to a single message (daa-wx1)
- validate tool result messages when filtering conversation history
- validate MCP tool schemas to ensure DeepSeek API compatibility (daa-fj0)
- root cause of 400 Bad Request identified - payload size limit (daa-gd9)

### Other

- cargo audit failures fixed (daa-nnu)
- cargo audit fails in CI (daa-nnu)
- close daa-fj0 - root cause identified and fixed (daa-fj0)
- investigate root cause of 400 errors (daa-fj0)
- enable TRACE logging in the legacy debug wrapper for easier debugging
- clarify EventSource error response body limitation
- DeepSeek API returns 400 Bad Request on streaming chat completion (daa-gd9)

## [0.5.1](https://github.com/euri10/acp-llm-adapter/compare/v0.5.0...v0.5.1) - 2026-06-22

### Fixed

- *(acp)* classify invalid prompt blocks as Invalid params

## [0.5.0](https://github.com/euri10/acp-llm-adapter/compare/v0.4.1...v0.5.0) - 2026-06-16

### Added

- *(acp)* add ACP parity
- *(usage)* accumulate token usage across prompt turns in PromptResponse

### Fixed

- *(usage)* extract and apply context_length from model specifications

### Other

- backfill historical changelog ([#5](https://github.com/euri10/acp-llm-adapter/pull/5))

## [0.4.1](https://github.com/euri10/acp-llm-adapter/compare/v0.4.0...v0.4.1) - 2026-06-11

### Fixed

- *(serve)* exit on client disconnect and termination signals ([#3](https://github.com/euri10/acp-llm-adapter/pull/3))

### Other

- *(error)* add tests for error.rs, coverage 36% -> 100%

## [0.4.0](https://github.com/euri10/acp-llm-adapter/compare/v0.3.1...v0.4.0) - 2026-06-10

### Added

- *(deepseek)* add usage_update telemetry to track token consumption
- add usage_update telemetry to acp-llm-adapter (daa-ik5)
- populate ACP _meta with historyJsonlPath; replace debug script

### Other

- Update issues (daa-ik5 closed)
- fix broken architecture table links in README
- isolate test session state from real XDG_STATE_HOME
- replace manual publish workflow with release-plz

## [0.3.1](https://github.com/euri10/acp-llm-adapter/compare/v0.3.0...v0.3.1) - 2026-06-09

### Fixed

- derive session titles from the first prompt instead of empty history

### Other

- update Cargo.lock for the 0.3.0 release

## [0.3.0](https://github.com/euri10/acp-llm-adapter/compare/v0.2.0...v0.3.0) - 2026-06-09

### Added

- populate session titles and update timestamps in ACP session metadata
- list all persisted sessions sorted by recency
- add detailed request logging for DeepSeek API debugging

### Fixed

- resolve DeepSeek API 400 Bad Request failures
- persist session history after each prompt turn

### Other

- update the README module map to reflect the current architecture
- apply clippy and formatting cleanup required by the project lint policy

## [0.2.0](https://github.com/euri10/acp-llm-adapter/compare/v0.1.1...v0.2.0) - 2026-06-07

### Added

- introduce a crate-level `AdapterError` and switch domain function signatures to it
- add targeted strictness lints for safer adapter development

### Changed

- extract session, development, ACP, DeepSeek, MCP, prompt-turn, and built-in tool logic into focused modules
- split large inline test modules into module-local test files

### Other

- expand MCP, ACP, tool routing, and requester wrapper test coverage
- remove stale dead-code suppressions and clarify boxed future aliases

## [0.1.1](https://github.com/euri10/acp-llm-adapter/compare/v0.1.0...v0.1.1) - 2026-06-05

### Other

- make the debug adapter launcher more generic
- update ACP coverage, installation, alpha-status, and debugging documentation

## [0.1.0](https://github.com/euri10/acp-llm-adapter/releases/tag/v0.1.0) - 2026-06-05

### Added

- bootstrap the ACP adapter server with DeepSeek streaming prompt sessions and initialize handshake support
- add prompt cancellation, local tool-call handling, permission modes, and prompt-turn request limits
- add read, write, edit, shell, and local navigation tool support through ACP client capabilities
- support stdio and HTTP MCP servers
- persist, load, list, and resume sessions, including embedded text context and session setting notifications
- emit optional ACP plan and slash-command updates
- add the hidden development smoke-test flow, setup guide, GitHub Actions CI, and crates.io metadata

### Fixed

- handle non-UTF-8 `read_file` errors
- expose ACP model session options and additional directories
- route write and edit operations through the client filesystem
- route terminal commands through ACP terminal methods when available
- retry DeepSeek SSE streams on transport errors before the first event
- handle null `write_text_file` responses from the client

### Other

- add architecture documentation and design principles
- raise test coverage above 90%
- bump the MSRV to Rust 1.95
