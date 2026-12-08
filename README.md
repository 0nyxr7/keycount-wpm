# keycount-wpm

Real-time typing speed (WPM) as a single number on the right edge of the screen, for Wayland compositors that support layer-shell (Hyprland, Sway, and others).

## Privacy

Only a running total of key presses is kept in memory. Key names, order, logs, and disk storage are not used. Restarting resets the count to zero.

## How WPM is calculated

5 keystrokes count as 1 word. The rate is smoothed with an exponential decay of about 5 seconds, so it reacts quickly and drops to 0 when you stop typing. Modifier keys (Shift, Ctrl, Alt, Meta, Caps Lock) are not counted.

## Requirements

- Rust and Cargo
- A Wayland compositor with the `wlr-layer-shell` protocol
- Read access to `/dev/input` devices

## Input permissions

The program reads keyboards directly through evdev, so your user must be in the `input` group:

```bash
sudo usermod -aG input $USER
```

Log out and log back in for the change to take effect.

## Build and run

```bash
cargo build --release
./target/release/keycount-wpm
```

The overlay is click-through, so it does not block clicks on the windows underneath.
