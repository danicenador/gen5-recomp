# Environment variables

Every `GEN5_*` variable gen5 reads, in one list. The other documents describe
the ones that belong to what they cover in more detail; `src/env.rs` declares
and parses them all.

gen5 reads them once, when it starts, and stops with an error naming the
variable if a value does not parse, instead of running as if it were unset.
It warns about a `GEN5_` variable it does not know, which is usually a typo.
The same rules hold for all of them:

- An empty value is the same as leaving the variable unset.
- Switches are `1` (on) or `0` (off).
- Memory addresses and lengths are hexadecimal, with or without `0x`.

## Playing

These apply to `run` and, where it makes sense, to `boot`. The ones that
match a `run` option apply to one launch and are not saved; a `run` option
given too wins over its variable.

| Variable | Value |
| --- | --- |
| `GEN5_SETTINGS_FILE` | A preferences file to use instead of the install's `pc-settings.json`. |
| `GEN5_STATE_DIR` | A directory for `save.bin` and `firmware.bin` instead of the install, for isolated playthroughs. |
| `GEN5_AUTO_CONTINUE` | Switch: skip the title screen and continue the save, like `--continue`. `0` turns the saved preference off for one launch. |
| `GEN5_RESOLUTION` | `WIDTHxHEIGHT` to draw at, like `--resolution`. |
| `GEN5_SCALE` | A multiple of the DS resolution to draw at, 1 to 8. `boot` saves screenshots at it. |
| `GEN5_WIDESCREEN` | Switch: draw the top screen 16:9, like `--widescreen`. |
| `GEN5_FPS` | How often the window draws, like `--fps`: `ds`, `display`, `uncapped` or 1 to 1000. |
| `GEN5_SPEED` | Start fast-forwarding at this many times the game speed. |
| `GEN5_GPU` | Switch: `boot` draws with the GPU renderer even at scale 1, to compare it with the software one. |
| `GEN5_SOUND` | `off` acknowledges sound commands without playing them; `on` is the default. |
| `GEN5_OVERLAY_LOG` | A file to log, each frame they change, the overlays in RAM, the field menu and the bottom screen's engine and layers. |

## Headless runs

These are for `boot` ([Testing and debugging](debugging.md)).

| Variable | Value |
| --- | --- |
| `GEN5_INPUT` | Buttons to hold over frame ranges: `first-last:button+button,...`, for example `1300-1305:start`. |
| `GEN5_INPUT_FILE` | A file of the same entries, one per line, with `#` comments, instead of `GEN5_INPUT`. It is read again every 60 frames. |
| `GEN5_TOUCH` | Touches over frame ranges: `first[-last]:x:y,...`. |
| `GEN5_SCREEN_EVERY` | Frames between screenshots (default 30). |
| `GEN5_SCREEN_RANGE` | More screenshots in one stretch: `first-last:every`. |
| `GEN5_BOOT_SECONDS` | Seconds without a new frame before the watchdog stops the run (default 20; 0 disables it). |
| `GEN5_BOOT_FPS` | Frames per second at most, to follow a run live (default 0: as fast as possible). |
| `GEN5_AUDIO_WAV` | A WAV file to record the sound to, at the DS mixer rate. |
| `GEN5_INTERP_SHOTS` | Switch: when a frame shows a new 3D list, also save the frame before it drawn half way to that list (`frame-NNNNN-half.png`). |

## Diagnosis

| Variable | Value |
| --- | --- |
| `GEN5_STOP_FILE` | Stop with the full report once this file exists (checked every 60 frames). |
| `GEN5_3D_TRACE` | `first[-last][:path]`: describe every polygon of the 3D lists that follow those frames, and box tests, to `path` (default `3d-trace.txt`); a range writes one `path.frame` file per list. |
| `GEN5_INTERP_TRACE` | `frame:path`: log each interpreted instruction, with the registers before it, from that frame on (at most a million lines). |
| `GEN5_PROFILE` | A CSV file for each frame's host times (game code, 3D, 2D, capture, sound) and polygon count; every frame is drawn, as in the window. |
| `GEN5_DUMP` | Memory to add to a stop report: `address:length,...`. |
| `GEN5_CHECK_SP` | Switch: stop when a recompiled function returns with sp not where it was on entry. |
| `GEN5_SP_LIMIT` | Stop when a call is made with the system-mode sp above this address, to catch code that pops more than it pushed. |
| `GEN5_DEBUG_HISTORY` | Where `gen5 debug` records each version of the save; it sets this itself. |

## Internal

`run` and `boot` start the game in a second gen5 process, which they start
again after the game asks for a soft reset. They set these on it; there is
no reason to set them by hand.

| Variable | Value |
| --- | --- |
| `GEN5_RUNTIME_WORKER` | Switch: this process runs the game. |
| `GEN5_SOFT_RESTART` | Switch: the game is starting again after a soft reset. |

## Building

`GEN5_COMMIT` is read by `build.rs` when gen5 is compiled, not by gen5: the
commit to record as the one gen5 was built from, instead of asking git.
