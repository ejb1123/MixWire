<img src="packaging/icons/128.png" width="80" height="80" alt="">

# MixWire

MixWire is a desktop audio mixer and microphone processor written in Rust. The mixer, signal graph, live meters, effects and profiles share one engine across platforms.

| Platform | Audio backend | App routing |
|---|---|---|
| Linux | PipeWire and WirePlumber | Creates virtual devices, routes apps and manages system defaults |
| Windows x64 preview | WASAPI shared mode | Captures playback through loopback and uses installed cable endpoints |
| macOS Intel and Apple silicon preview | Core Audio | Uses installed cable endpoints |

### Windows and macOS preview

These builds need native hardware validation. Windows requires local Unix-domain socket support for the background engine. The Windows installer is unsigned. The universal Mac app is ad-hoc signed and has no Apple notarization. On Mac, copy MixWire to Applications and allow microphone access when prompted.

1. In **Routing**, select a physical microphone and a physical speaker or headphone output. Leaving a hardware strip on **System default** follows device changes.
2. To send processed voice into a call, assign **Processed Mic** to the playback side of an installed virtual cable. In the calling app choose that cable’s recording side as the microphone.
3. To bring app audio into **Game**, select a different cable’s recording side on that strip. Set the app’s output to the same cable’s playback side. On Windows, **Desktop audio** can capture a playback device directly. Monitor through a different output to avoid a loop.
4. Connect strips in **Graph** or **Patchbay**. Virtual strips stay silent when unassigned. An explicitly selected device waits for reconnection if it disappears.

MixWire does not install a virtual driver on these platforms. Creating a virtual strip creates an internal bus. Choose per-app and system defaults in OS or app settings. Mixer-only microphones and unity gain control are Linux features. Keep input and output cables separate because some drivers expose paired endpoints with unrelated IDs. Use matching device rates where possible. The native backend uses the first two channels, converts sample rates with linear interpolation, and does not compensate for long-term clock drift between devices.

Build on a native host using stable Rust with `cargo test --locked` and `cargo build --release --locked`. The native service test uses an empty layout and a private socket directory. For Windows packaging install LLVM for `llvm-rc` and NSIS, create `target/dist`, then run `makensis packaging/windows.nsi`. For Mac packaging install both Rust Darwin targets, build with `cargo build --release --locked --target aarch64-apple-darwin --target x86_64-apple-darwin`, then run `bash packaging/macos.sh`. The Desktop packages workflow builds all three platforms.

Session files live beside `config.toml` under `%APPDATA%\MixWire` or `~/Library/Application Support/MixWire`. Stop the engine from **Desktop** before moving or uninstalling the app. Disable login startup before removing the Mac app.

## Linux and PipeWire

The starter layout creates these PipeWire nodes while the mixer is running. You can replace or remove all of them.

| Node                | Kind          | Purpose                                              |
|---------------------|---------------|------------------------------------------------------|
| MixWire Game / Music / Chat | `Audio/Sink` | Point apps at these. OBS can capture each one separately. |
| MixWire Stream Mix | stereo `Audio/Source` | Select in OBS or a recording app to capture only enabled Stream sends. |
| MixWire Main           | playback stream | Mixes the buses with per-bus gain and plays to your hardware sink. |
| MixWire Microphone           | capture stream  | Pulls from your hardware mic.                        |
| MixWire Processed Mic    | `Audio/Source`  | Mic after highpass, noise gate and compressor. Pick this in Discord/Teams/OBS. |

Everything on the audio path runs in libpipewire's real-time data thread and touches
only atomics and lock-free single-producer/single-consumer rings. No allocation, no
locks, no syscalls other than a clock read for the timing probe.

## Linux build and run

```sh
nix develop            # rustc, cargo, clippy, pkg-config, pipewire headers, perf, flamegraph
cargo run --release          # native GUI (egui): faders, meters, perf panel
cargo run --release -- --tui # terminal UI instead
cargo test             # DSP unit tests
cargo bench            # criterion micro-benchmarks for the DSP chain and mixer
```

Run `mixwire` to open the mixer. The first window starts a background engine. Closing or relaunching the window leaves the same PipeWire streams running. Use **Desktop → Stop audio and quit** to disconnect them. The TUI and headless benchmark run standalone and require the engine to be stopped first.

### Background audio and shortcuts

**Desktop** lets you opt in to login startup, global shortcuts and push to talk. On desktops with a StatusNotifier tray, use the icon to reopen the window, mute hardware inputs, adjust hardware outputs or stop the engine. Global shortcuts require a working GlobalShortcuts desktop portal. The Desktop panel shows the assignments the portal returns.

The suggested bindings are Ctrl+Alt+M for global microphone mute, Ctrl+Alt+Up/Down for output gain and Ctrl+Alt+Space to talk. Set up a working Talk binding before enabling push to talk. It starts closed and gates every hardware input. Individual strip mutes and global mute take priority. Virtual playback inputs remain audible.

For desktops with custom key bindings, use these commands. Bind Talk to both press and release.

```sh
mixwire --engine                 # run without opening a window
mixwire --control status
mixwire --control mute           # preserve individual mute switches
mixwire --control volume-up      # +1 dB on hardware outputs
mixwire --control volume-down
mixwire --control talk-start     # key press
mixwire --control talk-end       # key release
mixwire --control stop
```

The engine stores changes in the session file and accepts local commands through a Unix socket in your private `XDG_RUNTIME_DIR`. One engine can run per runtime directory. Stop it before switching to a different `--config` file.

### Channel effects

Open **… → Effects** on a strip or select a graph card and click **Effects**. The rack starts bypassed. Adjust the three EQ bands by up to 12 dB. Noise reduction attenuates quiet bands below a threshold. Gate, compressor and peak limiter use dB thresholds, with zero disabling each effect. Place the EQ before or after compression. The limiter runs last. The original microphone processing in the device configuration remains independent. Use **Reset effects** to clear the rack.

### Linux packages

Run `nix build` and launch `./result/bin/mixwire` for the Nix package. For x86-64 AppImage and Flatpak builds, run the following from the project root with Cargo, PipeWire development files, patchelf, squashfs-tools, curl and Flatpak installed.

```sh
CARGO_PROFILE_RELEASE_DEBUG=0 cargo build --release --locked
bash packaging/build.sh
(cd target/dist && sha256sum -c SHA256SUMS)
```

The AppImage uses the host PipeWire libraries and requires a glibc version compatible with the build host. The Flatpak targets Freedesktop Platform 26.08, uses its own config directory and requests access to the PipeWire socket for routing and capture. Use desktop startup settings for Flatpak autostart. Host WirePlumber policy installation is for native builds. Set `CHECK_FLATPAK=1` to smoke-test the packaged executable with an installed runtime.

The Linux packages workflow builds downloadable artifacts on manual dispatch. Pushing a version tag matching `v*` additionally creates a GitHub release with both packages and SHA-256 checksums.

### Set Linux sound defaults

Open **Routing** and select **Desktop output** or **System microphone**, or use **…** on a mixer strip. To mix desktop audio, choose a virtual input such as **MixWire Game**, connect it to **Main**, and select your headphones on **Main**. For voice calls choose **MixWire Processed Mic** as the system microphone. Apps set to a specific device may need to be switched to their default setting.

These controls change WirePlumber's system defaults immediately. Choosing a mixer device pins the corresponding hardware strips to their current devices so they keep working. Select **System default** on a hardware strip to resume following changes. Hardware assignments autosave. Profiles do not override system defaults.

### Unity gain and desktop volume

In **Routing**, open **Unity gain** under a connected hardware input or output. The same control is in each hardware strip’s **…** menu. Lower your speakers before enabling it. The device and its connected MixWire streams will return to 100% (0 dB) when their PipeWire sliders move. **System mute still works.** Other apps using the same hardware share its device level. Analog preamps and physical controls remain device dependent.

The setting follows the device name across reconnects and saves with the profile. **Unity gain devices** lets you remove a saved choice even while the device is unplugged. Turning it off or stopping the engine normally restores the previous levels on connected nodes when possible. A crash or unplug can leave a device at 100%.

To use the desktop volume keys as your master, choose a MixWire virtual input as **Desktop output**, route it to your speakers and choose the corresponding hardware strip under **Desktop volume**. The desktop slider now controls that entire output mix, including other inputs. The virtual input passes audio at unity to other sends, so check their levels before linking. Desktop mute silences the bus and linked output without changing strip mute switches. A different desktop default pauses the link. Select **System control** to unlink.

The link uses the PipeWire channel mixer and requires support for its volume limits. Desktop changes are capped at 0 dB. MixWire can still boost the strip above unity. The tray and volume shortcuts adjust the selected output while its bus is the desktop default.

Run `MIXWIRE_UNITY_TEST=1 bash tests/pipewire.sh` after building to verify gain, mute, independent sends and restoration on simulated devices.

### Mixer-only microphones (optional, Linux)

Tested on PipeWire 1.6.11 and WirePlumber 0.5.19 with the standard user sockets. This changes per-user audio policy for all desktop apps. Avoid installing it on machines with custom socket or access policies. Leave it off if you need uninterrupted access to a physical mic.

1. Under **Routing → Mixer-only microphones → Setup**, click **Install user policy**. Sign out and back in to load both services with the new configuration. Installation alone leaves the mode off.
2. Choose a virtual output as **System microphone**. Check its sends first. Anyone recording this mix can hear every connected input.
3. Click **Enable** and check for the green **On** label. Ordinary PipeWire clients and PulseAudio apps using pipewire-pulse see the mixer's recording devices. WirePlumber redirects managed capture requests for other microphones to the selected mix. Apps may still pick another mixer output. Restart an app if it caches its device list.
4. **Turn off** restores visibility immediately. The mode lasts only while the selected node exists. Stopping the engine, an engine crash, removing the output or recreating it can restore direct mic access, even for an ongoing recording. Check the indicator again after layout changes. This setting is deliberately excluded from saved mixes.

This is a routing convenience. Direct ALSA access, privileged clients, custom links, sandbox policies and manager connections are outside the tested scope. Do not rely on this mode as a privacy mute.

Use **Setup → Remove user policy** while the mode is off, then sign out and back in. If the audio session fails to start, move the files below out of their directories and sign in again. The installer uses XDG_CONFIG_HOME and XDG_DATA_HOME where set.

- `~/.config/pipewire/pipewire.conf.d/90-voicemeter-pipewire.conf`
- `~/.config/wireplumber/wireplumber.conf.d/90-voicemeter.conf`
- `~/.local/share/wireplumber/scripts/voicemeter.lua`

After building, run `nix develop --command bash tests/mixer-only.sh` to exercise a private daemon with simulated inputs, native and PulseAudio clients, hotplug, explicit device requests and crash recovery.

### Route and save a mix

Open **Strips** in the Mixer toolbar to adjust all channel widths. **Auto** fits the window between 88 and 144 px and centers the strips on wider screens, **Slim** sets 88 px, and **Normal** sets 144 px. Use the slider for a custom width from 88 to 220 px. The width saves with your mix. Hover a shortened name to read it in full.

Hover an input strip to highlight its destinations, or an output strip to see its contributing inputs. Hover a send button to trace the same destination across the mixer. A filled dot means the send is connected.

**Graph** shows the same routes as **Mixer** and **Patchbay**. Drag cards to reposition them and use **Auto arrange** to reset their positions. Select a card to assign a running app or hardware device. Apps sharing the same name and direction share one rule. Drag between the round sockets to connect channels, or click the two channels in either order to toggle the route. Click a cable to disconnect it. Escape cancels a pending selection. Changes affect audio immediately and autosave with the mix.

Each graph channel shows its live post-fader peak in dBFS. The white marker holds the recent peak for 1.5 seconds. The fixed tick marks 0 dBFS. Idle means the channel is not processing audio blocks.

Drag a strip name left or right within its section, or use **… → Move left** or **Move right**. The order saves with the layout. Links, effects and levels stay with the strip.

Click **+** in a mixer section to add a strip. Double-click its name, type a new name and press Enter to save or Escape to cancel. Right-click the name or open **…** to rename or remove a strip.

Each Patchbay column is an independent output mix. In the starter layout, **Main** feeds your headphones or speakers. Choose **MixWire Processed Mic** as the microphone in a call and **MixWire Stream Mix** as the recording input in OBS. Stream Mix starts silent. Connect the inputs you want to record in that column.

The mixer reads left to right. **Hardware inputs** capture from microphones or interfaces. **Virtual inputs** are playback devices for apps. **Hardware outputs** play to speakers or headphones. **Virtual outputs** appear as recording devices in apps. In KDE, right-click the speaker icon and enable **Show virtual devices**.

1. Open **Devices & profiles** to rename, add, hide or remove devices. Pick the microphone or speakers next to the strip name, including when creating a strip. Choose mono or stereo and optionally enable the mono mic processing chain. **Empty layout** clears the editor. **Starter layout** restores the device list from the TOML config. **Apply & save layout** activates the changes. Unchanged strips retain their PipeWire streams. A changed or removed strip can interrupt its own audio.
2. Click a hardware strip’s selector to switch devices immediately. Click **Assign app** on a virtual strip to pick an active app. Click an assigned app again to send it back to the system default. The **Routing** tab shows all assignments together. A device selection applies to streams with the same app name and direction. Choose **Follow system default** to follow changes to the system device. Apps routed straight to headphones bypass the mixer.
3. Click a destination on an input strip or use **Patchbay** to connect any input to any output. Each output has its own fader and mute. Connecting a microphone directly to speakers can cause feedback. Hardware monitoring gain is in Routing. Use headphones before enabling monitoring.
4. For a quick stereo input, enter a name in **Patchbay** and click **Add bus**. It connects to the first active hardware output if present. New virtual outputs start disconnected. The engine supports up to 256 active strips per direction and 1,024 active input/output pairs including disconnected pairs.
5. The GUI checks for changed levels, mutes, sends, monitoring and routes every 250 ms and saves them to `config.session.json` beside the TOML config. The last active mix returns on startup. **Save mix** writes immediately. Unapplied edits stay out of the active mix. For named snapshots use **Save as profile** in **Devices & profiles**. Choose a saved profile and click **Load profile** to activate it and make it the startup mix. Applying or loading a mix restores its saved monitoring connections. The TOML file still supplies DSP and audio engine settings.

Rules use device node names and resolve new object serials as streams or devices reappear. While a device is missing, WirePlumber controls fallback. A PipeWire daemon restart requires relaunching the mixer. The TUI controls levels and mutes. Edit sends and save in the GUI.

Run `cargo build --locked` then `bash tests/pipewire.sh` for a private PipeWire/WirePlumber graph test. It requires the PipeWire CLI tools, WirePlumber 0.5, dbus-run-session and Perl. Run `MIXWIRE_BACKGROUND_TEST=1 bash tests/pipewire.sh` with Xvfb installed to exercise window restarts, stable node identity and shortcut persistence.

TUI keys: `↑/↓` select strip, `←/→` gain ±1 dB (`shift` ±6), `0` unity, `m` mute,
`r` reset perf counters, `q` quit.

Config lives at `~/.config/mixwire/config.toml` (see `config.example.toml`, or
`mixwire --print-default-config`). Empty `target` strings mean "PipeWire default".
Use `pw-cli ls Node` to find the `node.name` of each device you want to assign.

Existing installations keep using `~/.config/voicemeter/` until a MixWire config or session exists. Internal PipeWire IDs and policy filenames stay unchanged so saved routes and system defaults continue to work.

## Measuring performance

Three layers, cheapest first.

**1. Micro-benchmarks** (`cargo bench`). Pure DSP cost per block, no PipeWire. Compare
against the quantum budget: 128 frames at 48 kHz is 2667 µs, 256 frames is 5333 µs.

**2. In-process RT probe.** Every callback is timed with a monotonic clock read.
The TUI's bottom panel and `--headless` report show per stream:

- `avg µs` / `max µs`: callback cost. `max` is what matters; one late callback is an audible click.
- `budget µs`: the quantum PipeWire actually gave us, in time.
- `max %`: worst callback as a share of budget. Green under 20%, red over 50%.
- `under`: ring ran dry while the producer was live (a glitch on the output).
- `over`: ring was full while the consumer was live (a glitch on the input).
- Header: the RT scheduling policy of the data thread as the kernel reports it,
  whether `mlockall` succeeded, and process CPU.

Scripted run, 30 s, JSON for diffing between kernel/config changes:

```sh
mixwire --headless --duration 30 --json run.json
```

Reset counters with `r` after startup; the first cycle after a stream resumes is noise.

**3. System view.** `pw-top` shows every node's WAIT/BUSY against the quantum and
PipeWire's own xrun counter in the ERR column. `perf record -g ./target/release/mixwire --headless`
or `cargo flamegraph --release -- --headless --duration 20` for where the cycles go.
Release builds keep symbols (`debug = 1`) so these resolve.

## Getting actual real-time behaviour

Check the scheduling policy, memory lock status and actual quantum in Diagnostics.
The settings below are optional NixOS examples. Measure the effect of each change
with your own hardware.

- **Quantum.** A server minimum of 256 frames limits a 128-frame request to
  256 frames (5.3 ms at 48 kHz). To allow smaller buffers, for example, use

  ```nix
  services.pipewire.extraConfig.pipewire."99-low-latency"."context.properties" = {
    "default.clock.rate" = 48000;
    "default.clock.quantum" = 128;
    "default.clock.min-quantum" = 32;
    "default.clock.max-quantum" = 1024;
  };
  ```

  Watch `max %` and `under` in the TUI and check `pw-top` for xruns.

- **Memory locking.** If memory locking fails, check your user limits. The
  following example applies to members of the audio group.

  ```nix
  security.pam.loginLimits = [
    { domain = "@audio"; item = "memlock"; type = "-"; value = "unlimited"; }
    { domain = "@audio"; item = "rtprio";  type = "-"; value = "95"; }
    { domain = "@audio"; item = "nice";    type = "-"; value = "-19"; }
  ];
  users.users."your-username".extraGroups = [ "audio" ];   # add to the existing list
  ```

  Log out and in afterwards; `ulimit -r -l` should show 95 / unlimited.

The mixer uses Linux scheduling and memory locking without a custom kernel module.

## Layout

```
src/
  main.rs       CLI, headless report
  config.rs     TOML config
  service.rs    Background engine, local commands and window synchronization
  desktop.rs    Tray, shortcuts and login startup
  effects.rs    Per-channel rack and controls
  shared.rs     Channel state, atomics and performance counters
  engine.rs     Shared graph, audio buffers and DSP callbacks
  engine/pipewire.rs  Linux streams and device registry
  engine/native.rs    WASAPI and Core Audio streams
  engine/rate.rs      Streaming sample rate conversion
  native_desktop.rs   Windows and macOS tray, shortcuts and startup
  layout.rs     Device definitions and routing graph
  session.rs    Saved mixes and app routing
  policy.rs     Optional WirePlumber policy setup
  gui/graph_view.rs  Interactive signal graph
  dsp/          biquad highpass, noise gate, compressor, mic chain (pure, tested, benchmarked)
  perf.rs       /proc probes: thread scheduling policy, CPU, rlimits, mlockall
  gui.rs        egui native window: strips with painted meters, faders, perf panel (default)
  ui.rs         ratatui terminal UI (--tui)
benches/dsp.rs  criterion
```
