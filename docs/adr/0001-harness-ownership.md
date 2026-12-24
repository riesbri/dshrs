# 0001: Harness owns agent state; Rust owns presentation

**Status:** Accepted.

A terminal agent needs sessions, credentials, tools, and authorization. Harness provides all of them, and a direct model client would duplicate that ownership and lose behaviour.

dshrs uses Harness and its advertised capabilities. Rust owns transient rendering state only, and never keeps a second durable history, except the sent prompts that ↑ recalls ([ADR 0024](0024-prompt-history-across-sessions.md)). A narrow bridge ([ADR 0003](0003-sdk-with-bridge-plugin.md)) fills the gaps of the SDK.
