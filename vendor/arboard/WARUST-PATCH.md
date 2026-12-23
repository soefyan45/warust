# arboard 3.7.0, patched for warust

This is arboard 3.7.0 from crates.io (MIT OR Apache-2.0, see the license files),
used through `[patch.crates-io]` in warust's `Cargo.toml`. One change:

- `src/platform/linux/x11.rs`, `handle_selection_request`: a request for
  `text/plain;charset=utf-8` or `text/plain;charset=UTF-8` is answered with the
  `UTF8_STRING` data. arboard lists both in its TARGETS answer for text but
  stored only `UTF8_STRING`, so it refused them. Through GNOME's XWayland
  bridge, Chromium browsers then pasted nothing (soefyan45/warust#216).

Drop this folder and the `[patch.crates-io]` entry once an arboard release
serves those targets itself.

`src/lib.rs` also has `#![allow(warnings)]`: Cargo hides warnings of a
crates.io dependency (`--cap-lints`) but not of a path dependency, and CI
builds with `-D warnings`, so upstream's own warnings (deprecated `image`
calls, unneeded `unsafe` blocks on macOS) would fail the build.
