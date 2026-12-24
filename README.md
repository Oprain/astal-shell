# Astal Shell

A native Rust / GTK4 overview shell for Niri. The application no longer uses AGS, GJS, Bun, or Astal libraries. It retains the `astal-shell` executable and `services.astal-shell` Home Manager namespace.

This fork is maintained under [Oprain/astal-shell](https://github.com/Oprain/astal-shell) and derives from [knoopx/astal-shell](https://github.com/knoopx/astal-shell). The original Git history and GPL-3.0 license are retained.

## Run and develop

Run these commands on Linux inside your Niri session:

```bash
nix run path:.
nix develop path:.
cargo run
```

The flake provides reproducible Rust, GTK4, layer-shell, and runtime dependencies for `x86_64-linux` and `aarch64-linux`. `NIRI_SOCKET` must be present when starting the GUI. Commands that do not require a display:

```bash
cargo run -- --check-config
cargo run -- --version
```

`astal-shell --print-layout` prints estimated per-output margins using Niri's actual logical output dimensions; the GUI additionally measures its widgets before placing them.

## Home Manager and Stylix

Add the fork to your flake inputs:

```nix
inputs.astal-shell.url = "github:Oprain/astal-shell";
```

```nix
{ inputs, pkgs, ... }: {
  imports = [ inputs.astal-shell.homeManagerModules.default ];
  services.astal-shell.enable = true;

  # The shell inherits gtk.iconTheme, including Stylix's selected theme.
  # Set an override only if the shell should use a different icon theme:
  # services.astal-shell.theme.iconTheme = "Papirus-Dark";

  # Optional: use known coordinates instead of IP geolocation.
  services.astal-shell.weather = {
    latitude = 31.23;
    longitude = 121.47;
  };
}
```

The module installs the selected icon package and writes the inherited GTK/Stylix icon name into the shell configuration. Explicit `theme.iconTheme` overrides win. Without a module or explicit override, the application inherits GTK's session settings. Desktop application icons use GIO desktop files and `StartupWMClass`; themed names, absolute icon files, and status notifier pixmaps are supported. The package preserves the session's `XDG_DATA_DIRS` and adds Adwaita only as a fallback.

The default package comes from the flake; adding the overlay is optional. `services.astal-shell.package` still supports an explicit package override.

## Workspaces and overview positioning

Each GDK monitor is keyed by its output connector, matching Niri's `Workspace.output` and `Outputs` names. Its left indicators and bottom dock show only that output's workspaces and active workspace windows. Workspace clicks use stable workspace IDs, so duplicate indices on different displays are unambiguous. The active marker slides between buttons over 200 ms and changes direction smoothly during rapid switches. Disabling GTK animations makes the marker update immediately. Active, focused, and urgent workspaces have separate states. Hotplugging a monitor closes its windows and rebuilds them if the connector returns.

Margins follow Niri's overview zoom, workspace gap, output logical dimensions, and fractional pixel rounding. Bars are measured after GTK theme styling. If the gap cannot contain a bar and the requested clearance, the top and bottom bars hide; the left indicators remain when the side margin has room. Optional top-bar content collapses when the card width is too narrow. The dock scrolls rather than exceeding the card width. No per-display margins are needed.

The Niri KDL parser supports v1/v2 syntax, comments, includes, relative include paths, and `~/` paths. Once a second the shell checks file metadata for the JSON files, KDL root and its includes. It reloads configuration on change, including newly created optional includes and Home Manager symlink replacements. Malformed updates retain the previous valid configuration and log the error. Relative includes keep their original configuration directory when the root file is a Nix store symlink.

GTK wakes for incoming events and scheduled work such as the reveal delay, visible clock ticks and OSD timeouts. The shell keeps tracking monitor geometry while the overview is closed and defers panel updates and widget measurements until it reopens. During resolution or scale changes, surfaces hide while a fresh output snapshot is requested, then reappear with the new margins. Panel fitting uses the space between the rounded margins on fractional-scale outputs.

With a `programs.niri.settings` module available, the Home Manager module adds:

```nix
programs.niri.settings.layer-rules = [
  { matches = [ { namespace = "^astal-shell"; } ]; place-within-backdrop = false; }
];
```

For an unmanaged `config.kdl`, include the generated fragment:

```kdl
include "../astal-shell/niri.kdl"

overview {
    zoom 0.5
}
```

The layer rule keeps these surfaces in output coordinates. Custom rules that subsequently enable `place-within-backdrop` for the shell change that geometry and should be removed or narrowed.

Niri's opening animation progress is not exposed over IPC. The shell waits 300 ms when opening the overview and hides immediately on close. Switching workspaces does not restart this delay, so the bars remain mapped during vertical navigation. An empty workspace clears the dock's icons and background while preserving its surface and height. Increase `niri.revealDelayMs` if your opening animation is longer. The no-overlap calculation applies to settled overview cards; custom animations and dragging between workspaces need visual acceptance testing on the target compositor.

```nix
services.astal-shell.niri = {
  integration = true;
  configPath = null;       # use NIRI_CONFIG, then $XDG_CONFIG_HOME/niri/config.kdl
  overviewZoom = null;     # parse Niri's actual KDL; optional explicit override
  clearance = 3;           # logical pixels
  revealDelayMs = 300;
};
```

An explicit `overviewZoom` is also applied to managed Niri settings, keeping both sides aligned.

## Features and configuration

The top bar provides date/time, weather, MPRIS playback controls, network rates, CPU/RAM/disk meters, optional NVIDIA and battery status, an interactive PipeWire/WirePlumber volume control (left-click slider popover with mute toggle and mixer shortcut, scroll ±5%, middle-click mute, right-click `pavucontrol`), configurable quick actions, a notification center bell, and a StatusNotifier tray with D-Bus menus. Each player has a row of previous, play/pause and next buttons. Unavailable actions stay visible but disabled. The cover also reveals a play/pause shortcut on hover or keyboard focus. Local files and HTTP/HTTPS covers are supported. Remote images download in the background to `$XDG_CACHE_HOME/astal-shell/artwork`, with image validation, a size limit and retry delay.

## Notifications (astal-notifd)

`astal-notifd` is a standalone, headless Rust daemon implementing the freedesktop `org.freedesktop.Notifications` D-Bus interface (spec 1.2) plus a shell-facing `dev.astal.Notifd` interface. It holds notification history, handles `image-data`/`image_path` hints, action invocation, and DND (Do Not Disturb) state without GTK or a display. The shell subscribes over the session bus and renders toast popups, a top-bar bell with a count badge, and an interactive notification center that can be opened from the bell or toggled via D-Bus.

```nix
services.astal-notifd = {
  enable = true;
  defaultTimeoutMs = 5000;
  maxHistory = 100;
  replace = false;
};

services.astal-shell.notifications = {
  enable = true;
  maxPopups = 4;
  popupWidth = 340;
  position = "top-right"; # top-left | bottom-right | bottom-left
  showInOverview = true;
};
```

The `dev.astal.Notifd` bus interface exposes `GetSnapshot`, `Dismiss`, `DismissAll`, `ExpirePopup`, `InvokeAction`, `SetDnd`, `ToggleDnd`, `ToggleCenter`, read-only `Dnd`/`Count` properties, and `Changed`/`CenterToggleRequested` signals. `astal-notifd ctl` drives the same interface:

```bash
astal-notifd ctl status
astal-notifd ctl list
astal-notifd ctl dnd on|off|toggle
astal-notifd ctl dismiss <id>
astal-notifd ctl clear
astal-notifd ctl toggle-center
astal-notifd ctl invoke <id> <action-key>
```

Bind the center to a Niri key:

```kdl
binds {
    Mod+N spawn "astal-notifd" "ctl" "toggle-center";
}
```

Left-clicking a tray icon activates the application when it sets `ItemIsMenu` to false and opens the menu when it sets it to true. If the flag is missing, the shell prefers an exported menu and otherwise activates the application. Right-click requests the menu. Middle-click sends the secondary action. Tray icons verify themed icon names before using them and automatically fall back to flat `IconThemePath` files and HiDPI `IconPixmap` data (fixing Qt/Nextcloud items that export unthemed icon names alongside pixmaps).

Battery tooltips include charging/discharging time estimates, health, energy, power, voltage, temperature and device details when available. Multiple batteries use energy-weighted aggregation, with charge-based sysfs data supported. Nighttime weather shows the approximate lunar phase and retains the weather description. The bottom dock supports focus/center, double-click maximize, right-click or long-press close, and wheel focus cycling on that output. Volume and brightness OSDs appear on the focused output, with a resettable timeout and clamped progress; amplified volume retains its percentage label.

Workspace and dock buttons retain their identity when focus, urgency or titles change, so double-click gestures survive a focus refresh. Dock and workspace actions share a queue so each focus and column operation finishes before the next group starts. The dock combines wheel steps over 12 ms and tracks the requested window while Niri confirms focus. Cycling follows the active workspace on that output, including when the overview has no ordinary window keyboard focus. IPC disconnection hides the bars and active OSDs. Reconnection restores the current state.

Configuration is read from `$XDG_CONFIG_HOME/astal-shell`, falling back to `~/.config/astal-shell`. Files are never created or overwritten by the application, so Nix store symlinks remain read-only:

- `theme.json`: existing colors, font sizes/weights, spacing, opacity, border radii, focused/unfocused dock colors and optional `iconTheme`.
- `quickSettings.json`: quick action entries; `[]` disables all actions.
- `config.json`: Niri layout and weather settings.

```nix
# Keep the default Shutdown/Reboot/Logout actions and prepend a custom Lock button:
services.astal-shell.lockCommand = [ "hyprlock" ];

# Or replace quickSettings completely:
services.astal-shell.quickSettings = [
  {
    id = "lock";
    icon = "system-lock-screen-symbolic";
    label = "Lock";
    command = [ "swaylock" "-c" "000000" ];
    confirm = false;
  }
];
```

Command arrays are recommended. Command strings respect shell quoting but do not perform expansion or run through a shell. To intentionally use shell syntax, pass `[ "bash" "-lc" "your command" ]`. Confirmed actions run only after the dialog's Confirm button is pressed.

Weather uses HTTPS IP geolocation and Open-Meteo unless coordinates are configured. Disable it with `services.astal-shell.weather.enable = false`. The shell refreshes weather every five minutes and when weather settings change. Launching calendar/weather/system-monitor apps requires those apps in the user's environment. Opening the overview starts memory, disk, battery and NVIDIA sampling during the reveal delay. Closing it stops new queries, including `nvidia-smi`, while CPU and network counters keep their baselines. Unsupported hardware is omitted.

Volume updates use `pw-dump --monitor` from PipeWire to trigger `wpctl get-volume` from WirePlumber. The shell checks the level every 15 seconds as a fallback and polls every 400 ms while the monitor is unavailable. The Nix package includes both commands. The shell keeps the backlight sysfs file open and listens for changes, with timed reads for drivers that omit notifications. It rediscovers the device on read failure and periodically checks for hardware changes.

MPRIS signals refresh only the affected players. The shell reconciles the full player list every 15 seconds and refreshes tray items every 30 seconds. Thumbnail cache hits skip disk cleanup. The worker checks the cache at startup, after 16 writes or when a write exceeds 256 files or 32 MiB. It removes old thumbnails in batches to leave space for new covers.

## Verify

```bash
nix develop path:. -c cargo fmt --check
nix develop path:. -c cargo clippy --all-targets --locked -- -D warnings
nix develop path:. -c cargo test --locked
nix flake check path:.
```

CI runs formatting, Clippy, source unit tests and the Nix package build on
x86_64 and ARM64. Unit tests cover configuration, monitor-scoped state,
overview geometry, Niri IPC, system counters, batteries, weather and media
control permissions.

Check physical display hotplug, hardware controls and overview gestures in
your target Niri session. `ASTAL_SHELL_DEBUG_LAYOUT=1` enables layout and OSD
diagnostics and keeps layout measurements active even when the overview is hidden.
