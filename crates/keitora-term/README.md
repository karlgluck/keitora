# keitora-term

A terminal core with no UI. It holds a terminal model fed by a byte stream, plus the input and text
logic around it: keys, paste, wheel routing, sizing maths, selection, links and history search. It
starts no process.

## Use it

```toml
keitora-term = { git = "https://github.com/rudoi/keitora", tag = "term-v0.1.0" }
```

## Features

- `tracy`: zones on the stream's reader and writer threads. They are live only when built with
  `ZTRACING=1`.

The crate speaks no server's protocol. The stream's transport is the `stream::StreamPort` trait,
which a terminal server's client implements; the ports here need no server (`MemServer`,
`ReplayPort`).

## Modules

- `archive`: the local history archive.
- `buffer_text`: text from a terminal's rows.
- `cursor_hold`: the cursor hold, which reports a caret only once it has settled.
- `history_search`: search over scrollback.
- `keys`: an xterm-compatible key encoder.
- `links`: web and file links in terminal text, and the opener seam.
- `model`: the terminal model.
- `paste`: bracketed-paste rules.
- `render`: helpers a view uses: cells that fit, styled text spans, key-down routing.
- `rows`: a reader over a terminal's rows.
- `selection`: selection state and gestures.
- `selection_text`: the text of a selection.
- `stream`: the byte-stream client, the port seam and the stream's payload types.
- `term_fit`: sizing maths.
- `wheel`: wheel routing.

## Rust version

Rust 1.96 or later.

## Terminal engine pin

`alacritty_terminal` is pinned to `=0.26.0`. The model relies on that version's grid behaviour, so
a newer one is taken only with the model's tests rerun.

## Releases

Bump `version` in `Cargo.toml` in the pull request that changes the API. After the merge, tag the
merge commit on `main` as `term-vX.Y.Z`.
