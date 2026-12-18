# nodem-client

Desktop client for the [nodem](../nodem-rs) UI framework. It behaves like the `nodem-esp32` and
`nodem-nrf9151` firmware: the nodem-rs runtime renders into a framebuffer, commands arrive as text
lines, and an SDL2 window plays the part of the OLED.

```
cargo run --release -- -i                # window + commands on stdin, attached to the console
cargo run --release -- -i --port 1234    # ... and TCP control on 127.0.0.1:1234
cargo run --release                      # without -i: detaches from the console and runs in the background
cargo run --release -- --help
cargo run --no-default-features --features dom,vm   # headless
```

Features: `dom` (pages), `vm` (virtmach, `vm.*` commands, time interrupt), `sdl2` (window) and `peripherals` (simulated peripherals for the VM, see below); all on by default.
The pixel format is set by `--cfg nodem_mode=...` in `.cargo/config.toml` (rgb24, like the nRF).

## Control interface

Without `-i` / `--interactive` the client detaches from the console: it starts itself again in a
session of its own with no stdin/stdout/stderr (so closing the terminal does not end it) and the
command returns after printing the pid. If that process ends within 1.5 s (instance already running,
nothing to start, ...) the command says so; run it with `-i` to see the log. With `-i` it stays
attached, logs to stderr and reads commands from stdin. Detached it is controlled over TCP
(`--port`) or the cloud, and stopped with `kill <pid>` (`#quit`, or the Quit menu entry).

`-a` / `--attach <target>` connects to a client that is already running and sends it what is typed
(or piped) on stdin, printing its replies; the bytes pass unchanged, so binary commands such as
package uploads work too. `<target>` is an instance of the conf dir, a pid, or the path of a device
config (the file or its directory). It checks that the pid file is locked, i.e. the process is alive,
and connects to the instance's local control socket: `conf/<id>/control.sock` on Unix (a Unix domain
socket, mode 0600, left over after a crash and replaced at the next start) or the named pipe
`\\.\pipe\nodem-client-<hash of the directory>` on Windows. No network port is involved, so no
`--port` is needed. The connection is closed (and the command ends) when stdin ends or the client's
process ends. The control interfaces serve one client at a time: attaching replaces whoever was
connected on the socket. (A Unix socket path is limited to about 100 characters; with a longer conf
dir path the client logs an error and `--attach` does not work.)

Lines over stdin (`-i`), over the local socket (`--attach`), or over TCP (`nc 127.0.0.1 <port>`) when a port is configured: no port is opened
unless `--port <port>` or `port=<port>` in the configuration says so. `<port>` is a number (1-65535;
tried again every 10 s until it is free) or `random` (a random port from 1024 up; when it is taken
another is tried, 10 tries in all, then the client runs without a port). The address that was opened
is logged and written to `conf/<id>/listen`. `--port` overrides `port`; it is read at start.

 Everything nodem-rs understands (`info`, surface
commands, `page=`, `xml=`, `vm.*`, `pkg` uploads) works as on the firmware, plus the nRF's `#` commands,
each answered with `#<code>` (0 ok, 1 error, 2 malformed value):

| command | |
|---|---|
| `#reset` | restart the runtime (the reply is sent first) |
| `#debugger` | opens the window of the vm debugger (the menu entry Debugger does the same): the dashboard of virtmach (state, registers, memory, next instructions) drawn with nodem into a buffer of its own, like the menu, and buttons for RUN/PAUSE (Space), STEP one instruction (S, while paused), HALT = run to the next halt (H) and RESET (R). Closing the window (or Escape) lets the program run on. Needs the `vm` and `sdl2` features |
| `#quit` | stop the client (the reply is sent first). Only from the local interfaces (socket, TCP, stdin); the cloud gets `#1` |
| `#reg,<code>,<name>` / `#host[,<host>]` / `#ping[,<s>]` / `#status[,0\|1]` | stored as on the device; there is no cloud connection |
| `#nvs` | list the stored `key=value` pairs |
| `#stat` | four lines: `dev,<ping_interval_s>,`, `wifi,<status>,<ssid>,<dev_ip>,<mask>,<gateway>,<rssi>,` (simulated: always `connected` to `Direct`, 192.168.0.2 / 255.255.255.0 via 192.168.0.1, -50 dBm), `cloud,<registration>,<connection>,<server_address>,<name>,`, and one line per output this build drives: `sdl2,<on>,<w>x<h>,<fps>`, `iled,<on>,<w>x<h>,<fps>,<config>` (the config has commas of its own, so it is last), `oled,<on>,<config>,<w>x<h>,<fps>` and `fb,<on>,<fb>,<w>x<h>,<fps>` (`<on>` is 1 if the framebuffer is mapped to `sdl2` or `fb`, and for `oled` and `iled` if that output is configured by its entry) |
| `#output,window:<screen>[:<w>:<h>[:<x>:<y>]]` | show the framebuffer in a window on a screen (`<screen>`: its number or id, see `--list-screens`); `<w>:<h>` is the window's size in pixels (0 or none: the mapped framebuffer's size times `--scale`), `<x>:<y>` its place on the screen (none: centered). Applied live; bare `#output` is `window:0` |
| `#menu,<driver>` | where the right-click context menu is drawn: `sdl2popup[:<scale>]` (default; a borderless window per menu and submenu, `<scale>` window pixels per menu pixel, 2 without), `sdl2:<scale>` (an overlay on the output window, `<scale>` window pixels per menu pixel, 1-16; plain `sdl2` is scale 1) or `surface` (into the nodem surface, shown the way the `output` entry of `#nodem` maps it); bare `#menu` is the default. `--menu <driver>` overrides it for a run |
| `#overlay,<corner>` | shows the frame rate the surface is rendered at in a corner of the window, and next to it (toward the middle of the window) how the client is online: `onln` (connected to the cloud), `offl` (registered, not connected, e.g. while it connects again) or `reg` (not registered, so no connection is made); drawn with nodem's system font: `top-left`, `top-right`, `bottom-left`, `bottom-right`, or `off` (default, also a bare `#overlay`) |
| `#background_color,<#rrggbb>` | the color of the window where the surface is not drawn: around the image in a window or full screen that is larger than it, and the parts of an image that the mapping leaves outside the framebuffer. Default `#101010`, also a bare `#background_color`; stored as `background_color`, applied live |
| `#colors,<background>,<dots>` | the colors of the output window, each `#rrggbb` (or `#rgb`): the background (where nothing was drawn, and around the image) and the dotted border of an output nodem does not feed. Default `#101010,#404040`, also a bare `#colors`; stored as `colors`, applied live |
| `#output,screen:<screen>[:<w>:<h>]` | show it full screen on a screen. With `<w>:<h>` (both over 0) the screen is switched to the display mode of that resolution: the mode with exactly that size, the highest refresh rate, and among those the desktop's pixel format (else the lowest format value); a screen with no such mode stays in its desktop mode. Without them it keeps its desktop mode |
| `#nodem,<w>:<h>:<bpp>[,output:<x>:<y>:<sx>:<sy>]` | framebuffer size, applied live (the buffer is allocated again to fit, up to 8192 per side / 32M pixels); bpp is the build's. `output` maps the framebuffer onto the window like the `oled` of the firmware did (shifted by x, y, every pixel scaled sx x sy); without it the window shows an animated dotted border only. A `hub75` entry stays locked to nodem's internal resolution (128x64 pixels at most) and is only stored |
| `#hub75,...` | geometry is checked and stored only (no LED matrix) |
| `#cfg` | one `<key>=<value>` line for each of `nodem`, `oled`, `iled`, `hub75`, `sdl2` and `fb` (the ones this build has), in the order the cloud expects; the values are as stored, commas and all |

`pkg` uploads (also the ones the cloud pushes) are stored in the instance's `pkg.bin` and loaded at once and at every start; `ota` is rejected.


## conf dir and instances

All instances share one conf dir: `conf/` of this source tree, or `--conf` / `$NODEM_CLIENT_CONF`.

```
conf/config          defaults, read at every start: cloud_host, reg_code, device_name, ...
conf/int.pkg         the default package, used while an instance has none of its own
conf/*.pem           root certificates TLS to the cloud trusts (nothing else is)
conf/<id>/config     one instance: device_id, device_secret, serial, and what #nvs shows
conf/<id>/pkg.bin    the package it received
conf/<id>/pid        the process id, while it runs (locked: a second client of the same instance does not start)
conf/<id>/control.sock  the local control socket (named pipe on Windows), while it runs
conf/<id>/listen     the TCP address of its control interface (--port), while it runs
```

An instance is registered with the cloud (`POST /api/devices/register`, with `cloud_host` and
`reg_code` of the defaults) once, under a unique serial; the id the cloud issues names its directory.
It then connects to `wss://<cloud_host>/ws/device`, where the cloud sends commands and packages.

- `nodem-client <ID>` runs that instance (several IDs start all of them in the background), `--register` registers a new one (`--code`, `--name`, `--host` override the defaults).
- Without either: the only instance is started, none registers one, several are an error listing them.

`#reg` and `#host` only store the code/name and host that the next `--register` uses.

After the intro animation the client shows page 0, or runs program 0 if the packages have no page 0. `--page <N>` or `--program <N>` start that page/program instead. It is shown again after `#reset` and when a new package arrives.

## Running a fleet

A fleet is many instances of one pattern, each with its own directory in the conf dir, shown as frames
next to each other on a screen. Making them, registering them with the cloud and starting them takes
three steps.

**1. Set the registration defaults** in `conf/config` (or the conf dir of `--conf`): the host of the
cloud and the registration code it gave you, which every instance of the fleet registers with.

```
cloud_host=cloud.example.com
reg_code=ABC123
```

**2. Make the instances** with `generate_fleet`. This only writes directories (nothing is registered or
started yet), and nothing that exists is changed: if one directory of the fleet is there already, none is made.

```
cargo run --release --bin generate_fleet -- -w 128 -h 64 -n panel -c 12 --columns 4 -p fleet-peripherals.json
```

That makes `conf/panel-0` .. `conf/panel-11`, each with a `config` (its name, a random `serial`, the size
of the nodem surface and an `output` that is a frame, placed so that the frames lie next to each other in
rows of 4) and a copy of `fleet-peripherals.json` as its `peripherals.json`. `-w`, `-h`, `-n` and `-c`
are required; the options are `-s <screen>` (see `nodem-client --list-screens`), `--scale <N>` (window
pixels per nodem pixel, 2), `--columns <N>` (without it as many as fit the width of the screen),
`-p <FILE>` and `--conf <DIR>`. It warns if the frames do not fit the screen.

**3. Start them.** An instance that is not registered yet registers itself when it starts: with the
`reg_code` and `cloud_host` of the defaults, under its `serial`, and as the name of its directory (`panel-3`).
The credentials the cloud issues (`device_id`, `device_secret`) are kept in the `config` of the instance, so
this happens once. Give all the IDs, or a pattern (`*` is any characters, `?` exactly one; quote it so that
the shell leaves it alone), and each is started in the background:

```
cargo run --release -- panel-0 panel-1 panel-2
cargo run --release -- 'panel-*'
```

Each instance is its own process with its own window. Every one that is still running after 1.5 seconds is
reported with its pid, one that ends at once (already running, no such instance, ...) is reported as such. Their
messages (registration problems too) are gone with the console: run one instance with `-i` to see them. `-i`
cannot be used with more than one ID.

**Checking.** `-c` sends a command to every instance that is running (or to the IDs and patterns given)
without attaching, and prints the answers:

```
nodem-client -c '#stat' 'panel-*'      # cloud,registered,connected,<host>,<name>, for each
nodem-client -c '#quit' 'panel-*'      # stops them
```

`-c` can be given several times; the commands are sent in order. `-a <ID>` attaches to one instance to type
commands.

If registering does not work (no `reg_code`, the cloud cannot be reached, the code is refused), the instance
warns (visible with `-i`), runs unregistered under a random device id and the name of its directory, and tries
again at its next start; `--code` and `--host` override the defaults for one start. Instances that were registered stay registered:
running `generate_fleet` again needs another `-n` (or the old directories removed), and removing a directory
does not unregister it from the cloud.

## Icon

`assets/nodem-client.svg` is the logo. `assets/make-icons.sh` renders it (inkscape and ImageMagick)
into `icon-128.rgba` (embedded; the icon of every window the client opens), `nodem-client.ico`
(embedded into the Windows executable by `build.rs`) and `nodem-client.png` (256 px, for desktop
entries). Run it again after changing the logo.

## Simulated peripherals

With the `peripherals` feature the VM's `periph` interrupt (`gpio_*` functions) talks to peripherals
that `peripherals.json` describes: `<conf>/<id>/peripherals.json` of the instance, else `<conf>/peripherals.json`
(see `conf/peripherals.json.example`), read at every start and `#reset`.

```json
{ "columns": 3,
  "peripherals": [
    { "type": "led",    "pin": 4, "label": "Status", "color": "#00ff00" },
    { "type": "button", "pin": 5, "label": "Boot" },
    { "type": "switch", "pin": 6, "active_low": true }
  ] }
```

| field | |
|---|---|
| `type` | `led` (a digital output), `button` (a digital input, high while pressed), `switch` (an input that stays where it is put), `pwm` (a pin a program drives with `pwm_*`: the window shows the duty cycle in percent and the frequency under it), `adc` (an analog input for `adc_*`, set with a click, drag or the wheel on its tile: shown in percent of the supply), `i2c` (a device on an i2c bus: `port` is the bus, `address` (or `i2c_address`) its 7 bit address, `registers` what its registers start as, like `{ "0": 2, "0x10": 255 }` (the others are 0), `sda` and `scl` the pins of the bus, `baudrate` the bus speed in Hz it keeps up with, a faster bus gets a bus error (-3); the tile shows the address and `CHG`, the number of register changes) or `uart` (a serial port for `uart_*`: `port` is its number, `tx` and `rx` the pins it sends and receives on, one of them can be left out or `null` for a uart that only receives or only sends, and no other peripheral can have them; one tile with `<port>:<baud rate>` and under it, one line each, the bytes sent `TX` and received `RX`) |
| `pin` | the pin number programs address it by (`gpio_setup`, `gpio_write`, `gpio_read`, the `*_mask` functions: port p holds the pins p * 16 to p * 16 + 15) |
| `label` | the text of its tile (default `LED 4`, `Button 5`, ...) |
| `color` | `#rrggbb` of a led (default red) |
| `key` | (buttons) an SDL key name, such as `Space`, `A`, `F1` or `Left Shift`, or a list of them (`["Space", "Return"]`): the button is pressed while one of the keys is held down (and stays down until the last is let go), whichever of the client's windows has the keyboard (not while the context menu is open). A name SDL does not know is an error |
| `position` | `[column, row]` of its tile in the grid, counted from 0 (up to 31). Optional: a peripheral without one is placed right of the previous one, or at the start of the next row where `columns` ends; one after a positioned peripheral continues from there. Two peripherals cannot share a tile, and the window is as large as the grid they fill |
| `active_low` | the level is the other way round: a button or switch pulls its pin low, a led lights when it is driven low |
| `value`, `bits` | `value`: the percent an `adc` starts at (of the supply voltage), or the duty cycle a `pwm` shows until a program sets it up (0); `bits`: the resolution of an `adc`'s converter, 1 to 15 bits (12) |
| `connect` | `"<instance>.<pin>"`, on a button or switch: the level of the input is sent to that pin of another instance (its id or `device_name`) at the start and whenever it changes, as `^<pin>=<0\|1>` over its local socket; it is delivered once that instance is up. On a `pwm` the duty cycle is sent instead, as `^pwm<pin>=<value>,<hz>` with the value from 0 to 32768 (2^15, the whole period); an `adc` on that pin there takes it as its voltage. On a `uart` the bytes the program sends go to uart `<pin>` there as `^uart<pin>=<payload>` (ASCII; `\\`, `\n`, `\r` and `\xHH` stand for what is not printable); they arrive in its receive buffer, `^2` if it has no such uart, `^3` if the uart has no rx pin. The instance answers `^0`, or `^1` if the command is malformed, `^2` if the pin is no input there, `^3` if the pin is an input that does not take that kind of value (a level for an adc, a pwm value for a button or switch) |
| `columns`, `rows` | (top level, both optional) the size of the grid the peripherals are sorted into, in the order of the list: one of them gives the other, both have to hold them all, none makes the grid about square |

A pin that no peripheral names is an error for a program (`InterruptError`), as a pin the firmware does not
allow is. A led lights while its pin is an output (or, for `gpio_setup` mode 2, an open drain pulled low
with `active_low`) at the level that lights it; an input pin reads what the button or switch makes of it,
else what its pull says. `gpio_read` of an output returns the level written. The gpio, pwm, adc and uart functions
exist; all of `i2c_*` exist, with the VM as the controller.

While an instance with a `uart` runs, `<conf>/<id>/uart<port>.sock` (a local socket, `uart0.sock` for port 0) is its wire: everything a program sends is written to the clients connected to it, and what they write can be read by the program (`uart_read*`, up to 4096 bytes wait). The file is made at the start and removed when the instance ends.

The registers of each `i2c` device are also kept in `<conf>/<id>/i2c<port>-0x<address>.toml`, made at the start from `registers` (an existing file is read instead and wins):

```toml
[registers]
0 = 2
0x10 = 255
```

The file is watched: when it is edited the registers are reloaded (those it does not name become 0, a file with an error is ignored until it is fixed), and when a program writes registers the file is updated. A device has a register pointer like most chips do: the first byte of a write sets it, further bytes are stored from there, and the pointer moves on with every byte written or read.

The menu entry **Peripherals** (shown when there are peripherals), or the command `#peripherals`, opens a
window of its own with a tile for each (`-p` / `--peripherals` opens it at start): a led shows its state, a button is held down with the mouse, a
switch flips with a click. Escape or closing the window closes it; the simulation goes on without it.
