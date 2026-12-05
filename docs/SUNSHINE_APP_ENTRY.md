# EmuWiz as a Sunshine app (Moonlight)

Pick "EmuWiz" in Moonlight and land in Big Picture, the controller interface,
instead of the desktop. The server runs EmuWiz, the emulators, the mounts and
the saves; the client runs only Moonlight.

EmuWiz does not write Sunshine's configuration and does not call its API. You
add the entry yourself, once, in Sunshine's own web interface. Nothing below
needs a password or a pairing PIN from EmuWiz, and EmuWiz never reads
Sunshine's settings or state files.

## Add the entry

1. Open Sunshine's web interface on the server and go to **Applications**.
2. Choose **Add New** and fill in:

   | Field | Value |
   |---|---|
   | Application Name | `EmuWiz` |
   | Command | `emuwiz --big-picture` |

   Leave the other fields as they are. If `emuwiz` is not on the `PATH` of the
   user Sunshine runs as, give the full path, for example
   `/home/you/.local/bin/emuwiz --big-picture` or the full path of
   `EmuWiz-x86_64.AppImage --big-picture`.
3. Save. "EmuWiz" now appears in Moonlight's list for this server.

If you prefer to edit Sunshine's `apps.json` by hand, the same entry is:

```json
{
  "name": "EmuWiz",
  "cmd": "emuwiz --big-picture"
}
```

Add it to the existing `apps` list; do not replace the file. Keep a copy of
the file before you change it. Sunshine owns that file and its format: check
Sunshine's own documentation for the version you run.

## What the flag does

`emuwiz --big-picture` starts EmuWiz directly in Big Picture. Big Picture goes
fullscreen when a controller is connected, which in a stream is the pad
Sunshine provides for the Moonlight client; without one it stays a window and
F11 switches to fullscreen. EmuWiz reads that pad and never creates an input
device of its own.

`emuwiz` stays in the foreground for as long as it is open, which is what
keeps the Sunshine session alive. Quit EmuWiz, or choose "Quit app" in
Moonlight, to end the session.

## Limits

- The stream uses the server display's current resolution. EmuWiz does not
  change the display mode; a prepare/restore command pair is Sunshine's
  feature and is yours to configure.
- A/B can appear swapped because of a Moonlight client setting, not EmuWiz.
- Away from home, use your existing VPN. Do not open Sunshine's ports to the
  internet.
