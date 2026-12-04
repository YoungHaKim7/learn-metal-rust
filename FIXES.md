# Fix Log

The workspace did not compile: `shared/` and all eleven samples were written
against a raw `msg_send!` / `Sel::get(ptr)` / `Obj::get(ptr)` ABI that does not
exist in the pinned `metal-cpp-rs` dependency (rev `8e0cf87`, never existed in
any revision of the crate). The crate's real raw ABI is the typed wrapper layer
(`send0..send12`, `Sel::from_cstr`, `Class::from_cstr`) plus generated class
wrappers (`alloc()` / `new()` / `class()`).

## `shared/src/lib.rs` (rewritten)

- Removed the duplicate `Ref` / `Strong` imports (E0252: private `use` at the
  top conflicted with the `pub use` at the bottom).
- Replaced the fictional `msg_send!` / `Sel::get` / `Obj::get` AppKit layer
  with typed wrappers over the crate's public ABI (`NSApplication`,
  `NSWindow`, `NSView`, `NSEvent`, `NSDate`), mirroring the pattern used by
  `metal-cpp-rs`'s own examples (`examples/gui/appkit.rs`).
- `Frame.drawable` is now a typed `Ref<CAMetalDrawable>` instead of an
  untyped `Ref<Obj>`; samples call `drawable.texture()` directly.
- `App::run` keeps the owning `Strong<CAMetalDrawable>` alive across the
  frame callback (releasing it before present would tear the swapchain image
  away from the GPU).
- Added the AppKit start-up calls the hand-pumped loop requires:
  `-[NSApplication finishLaunching]`, `-setReleasedWhenClosed:NO`, and
  `-setContentsScale:` on the layer (windows never became key without
  `finishLaunching`; closing the window double-released it without
  `setReleasedWhenClosed:NO`).
- Stops the loop when the window closes (`isVisible || isMiniaturized`),
  not only on ESC.

## Samples

- **00–10**: all raw send paths now use the real API — `frame.drawable.texture()`,
  `command_buffer.presentDrawable(frame.drawable.as_raw())`,
  `Strong::<NSError>` for error out-params (`MTLError` does not exist).
- **01/02/07/09**: `texture2DDescriptor` + descriptor setters are `unsafe`
  calls in safe `main` — wrapped in `unsafe` blocks (E0133).
- **04**: `drawPrimitives(type, start, count, instanceCount)` does not exist;
  instanced draws use `drawPrimitivesInstanced(..., instance_count)`.
- **06**: `rotate_y` stored the transposed matrix — under the column-major
  convention used by every other matrix in the file (and by Metal's
  `float4x4`), the sign placement made the cube spin backwards
  (`rotate_y(-angle)`); fixed to column 0 = `(c, 0, -s, 0)`, column 2 =
  `(s, 0, c, 0)`. Also converted the bare integer literals in the
  `const VERTICES` table to `f32` (72 E0308 errors).
- **08**: missing `Frame` import for the `app.run` closure.
- **10**: capture code rewritten with the typed `MTLCaptureManager` /
  `MTLCaptureDescriptor` / `NSURL` wrappers. The hard-coded destination
  `1` was actually `MTLCaptureDestinationDeveloperTools`; it is now
  `CaptureDestinationGPUTraceDocument` (= 2, what writes an `.gputrace`
  file). `stop_capture()` fired on every frame after frame 60 (and kept
  printing) — now stops once, guarded by a flag.
- All crates: `#![allow(unsafe_op_in_unsafe_fn)]` (same as `shared`, matches
  the samples' `unsafe fn` style) and `upload()` uses
  `std::mem::size_of_val(data)` (clippy).

## `999Small_Projects/metal_todo_app`

- `gui/harness.rs`: `Harness::from_env` rebuilt as a struct literal
  (clippy `field_reassign_with_default`).
- `gui/mod.rs`: removed a no-op `as usize` cast (clippy).
- `src/main.rs`: collapsed three nested `if`s (clippy `collapsible_if`).

## Verification

- `cargo check --target aarch64-apple-darwin` — clean (also
  `x86_64-apple-darwin`).
- `cargo clippy --target aarch64-apple-darwin --all-targets -- -D warnings`
  — clean (the project's own CI gate); same on x86_64.
- `cargo fmt --all -- --check` — clean.
- The matrix math (rotate/translate/perspective/mat_mul under Metal's
  column-major memory layout, NDC depth in `[0,1]`) was verified
  numerically against Metal's `M * v` convention.
- Linking/running still requires a Mac (`cargo run -p window`, etc.).

## Round 2 — selector typos that would reproduce the same crash

After the rewrite above, six zero-argument getters in `shared/src/lib.rs`
still contained a stray `)` inside the selector string literal:

- `backingScaleFactor)` → `backingScaleFactor`
- `isVisible)` → `isVisible`
- `isMiniaturized)` → `isMiniaturized`
- `bounds)` → `bounds`
- `type)` → `type`
- `keyCode)` → `keyCode`

Sending an unregistered selector raises `NSInvalidArgumentException`
("unrecognized selector sent to instance"). Because `backingScaleFactor` /
`bounds` are called inside `App::new` and `isVisible` / `isMiniaturized` run
every frame, that exception unwinds through Rust frames, which aborts with
`fatal runtime error: Rust cannot catch foreign exceptions` — the same
signature as the original crash.

Also fixed: `NSView::bounds` now uses `send_stret::<NSRect>` — a 32-byte
struct return must go through `objc_msgSend_stret` on x86_64 (plain
`objc_msgSend` is only correct on arm64, where `_stret` does not exist).
The same correct pattern was already used by `999Small_Projects/metal_todo_app/src/gui/appkit.rs`.

Verification: `cargo check --target aarch64-apple-darwin` and
`--target x86_64-apple-darwin` clean for the whole workspace; `cargo clippy`
clean.
