# Dasrum

Dasrum is a Rust-based online music collaboration platform focused on
ultra-low-latency audio communication, multi-user sessions, and adaptive
audio synchronization.

## Project Structure

- `apps/desktop`: Native desktop application built with GPUI.
- `apps/server`: Backend services and session management.
- `crates/audio-engine`: Platform-independent real-time audio engine.
- `crates/protocol`: Shared communication protocols and message types.
- `docs`: Architecture, technical decisions, and research.
- `infra`: Infrastructure and deployment configuration.

## Engineering Principles

- Prioritize performance, maintainability, scalability, and readability.
- Follow idiomatic Rust and Rust 2024 Edition conventions.
- Prefer simple, explicit designs over unnecessary abstractions.
- Keep modules cohesive and dependencies minimal.
- Verify APIs against current official documentation.
- Use stable Rust unless nightly is demonstrably required.
- Do not introduce dependencies without a clear justification.
- Do not use deprecated APIs in new code.

## Architecture

- Maintain clear boundaries between UI, audio, networking, and backend logic.
- Keep the audio engine independent of GPUI and application frameworks.
- Keep shared protocol types independent of application implementations.
- Support cross-platform development, with Windows as the initial target.
- Avoid premature microservices and distributed complexity.
- Document significant architectural decisions and trade-offs.

## Real-Time Audio

- Treat the audio processing path as real-time critical.
- Never allocate or deallocate heap memory inside real-time audio callbacks.
- Never perform blocking I/O, logging, or mutex locking inside callbacks.
- Prefer bounded, lock-free communication between audio and worker threads.
- Preallocate and reuse audio buffers.
- Avoid unnecessary copying and format conversions.
- Keep audio processing independent of async runtimes.
- Handle device changes, buffer underruns, and overruns gracefully.
- Do not sacrifice audio stability for unmeasured latency improvements.

## Networking

- Prioritize low latency, predictable timing, and bounded buffering.
- Separate audio transport from session management and control messages.
- Handle packet loss, duplication, reordering, and network jitter.
- Validate all incoming network data.
- Avoid unbounded queues and retransmission of expired audio frames.
- Design for multi-participant sessions without assuming unlimited bandwidth.

## Audio Synchronization

- Account for independent hardware clocks and clock drift.
- Use adaptive jitter buffering and drift compensation where appropriate.
- Distinguish network latency from audio device and processing latency.
- Use monotonic clocks for local timing measurements.
- Do not assume participant clocks are synchronized.
- Avoid abrupt timing corrections that introduce audible artifacts.
- Do not claim that synchronization can eliminate physical network latency.

## GPUI

- Follow official GPUI patterns and documentation.
- Separate UI state from audio engine state.
- Never block the UI thread with audio processing or network operations.
- Avoid unnecessary rendering and state updates.
- Use GPUI testing and benchmarking practices when applicable.

## Rust Standards

- Prefer borrowing over unnecessary cloning.
- Use explicit error types at library boundaries.
- Avoid unwrap and expect in production paths unless the invariant is proven.
- Avoid unsafe Rust unless necessary and supported by documented invariants.
- Prefer static dispatch where appropriate without sacrificing clarity.
- Use workspace-level dependency management for shared dependencies.

## Security

- Treat all external input as untrusted.
- Enforce session authentication and authorization.
- Protect credentials, tokens, and private session information.
- Never commit secrets or hardcoded production credentials.
- Bound resource usage to prevent memory and connection exhaustion.

## Testing and Performance

- Write tests for meaningful behavior and regression prevention.
- Test packet loss, jitter, clock drift, and buffer boundaries.
- Prefer deterministic tests where possible.
- Benchmark latency-sensitive code before and after optimization.
- Measure end-to-end latency, jitter, packet loss, CPU usage, and underruns.
- Report measured results rather than unsupported performance claims.

## Validation

Run relevant checks after making changes.

    cargo fmt --all -- --check
    cargo check --workspace --all-targets
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace

Do not claim that checks passed unless they were actually executed.
Report platform-specific limitations and unavailable checks.

## Agent Workflow

- Inspect existing code and documentation before making changes.
- Preserve existing architectural boundaries.
- Keep changes focused on the requested task.
- Avoid unrelated refactoring.
- Update documentation and tests when behavior changes.
- State assumptions, trade-offs, and unresolved issues.
- Never fabricate APIs, benchmark results, or test results.
