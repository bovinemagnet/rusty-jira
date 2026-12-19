# ADR-015: Windows Main-Thread Stack

- **Status:** Accepted
- **Date:** 2026-12-19

## Context

GPUI draws on the process's main thread. In a debug build each builder call on a `Div` leaves a `Div`-sized temporary in the caller's frame, so a long render function needs far more stack than in a release build ([#151](https://github.com/bovinemagnet/rusty-jira/issues/151)). The main thread gets 8 MiB of stack on macOS and Linux, but Windows reserves only what the executable's PE header asks for, 1 MiB by default ([#153](https://github.com/bovinemagnet/rusty-jira/issues/153)).

The UI tests stand in for drawing: they run on libtest's threads, whose stack `RUST_MIN_STACK` sets, not on a main thread. On a 1 MiB stack, 36 of the 827 UI tests overflow in a debug build on aarch64 macOS, nearly all of them on the Releases screens. The other 791 pass. The same measurement could not finish on Windows CI: each run of the UI tests takes about three minutes there, and the job has an hour. `stack_headroom_tests.rs` keeps every UI test within 1.5 MiB on all platforms.

Two ways were open:

- **Shrink the render functions** until every test fits in 1 MiB. This chases a proxy: the tests do not draw on a main thread, frame sizes differ between compilers and architectures, and every later screen would have to stay within a quarter of the stack it has elsewhere.
- **Ask Windows for the stack the other platforms give.** The reserve is address space, committed only as it is used, so a larger reserve costs no memory until it is needed.

## Decision

- The desktop crate's build script passes `/STACK:8388608` to the MSVC linker for the `rusty-jira` binary (`cargo:rustc-link-arg-bins`), so the Windows main thread reserves 8 MiB, as on macOS and Linux. Only the binary is affected: test binaries and libraries keep their defaults.
- Only the MSVC target is handled, as it is the only Windows target the release builds. A GNU build would need `-Wl,--stack,8388608`.
- `crates/desktop/tests/windows_stack.rs` reads `SizeOfStackReserve` from the built executable's PE header on Windows and requires 8 MiB, so the setting cannot be lost unnoticed.
- The UI test guard stays at 1.5 MiB on every platform.

## Consequences

- A debug build on Windows has the same main-thread stack as on the other platforms, so the 1.5 MiB guard covers it with the same margin.
- Release builds reserve 8 MiB too. That is address space only; the memory committed is what drawing uses.
- Render functions still need to stay small: the guard, not the Windows default, is the limit they are kept within.
- A screen-by-screen check of a Windows debug build is still worth recording on #153, as the tests do not draw on the main thread.
