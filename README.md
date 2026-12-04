# wattwatch

Local telemetry from EcoFlow power stations, without depending on their cloud.

EcoFlow stations have no local API: they keep one TLS connection to the
vendor's MQTT broker and push everything there. wattwatch gets that stream
inside your network instead:

```
 station ──TLS:8883──► your router (DNAT) ──► Mosquitto ──bridge──► EcoFlow cloud ──► the app
                                                  │
                                                  └──:1883──► wattwatch run ──► bar widget, scripts, you
```

- The router redirects the station's MQTT connection to a Mosquitto broker on
  your LAN. Stations accept a self-signed certificate.
- Mosquitto bridges each station to the cloud **as the station itself**, so
  the official app keeps working, remotely too.
- `wattwatch run` subscribes to the local broker, decodes the protobuf
  telemetry, and serves it to local clients. With no internet, everything
  local keeps working.

Setting up the broker and the redirect: [docs/router-setup.md](docs/router-setup.md).

## Supported devices

Third-generation stations, which send protobuf: **DELTA Pro 3** and
**RIVER 3 Plus** (tested), the rest of the DELTA 3 and RIVER 3 lines (same
message layout, untested). Field names come from the
schemas in [tolwi/hassio-ecoflow-cloud](https://github.com/tolwi/hassio-ecoflow-cloud)
(Apache-2.0).

Anything wattwatch cannot name still shows up under `unknown` in the
snapshot. Other device types fit in as another `type` in the config.

## Build

```sh
cargo build --release
```

Rust comes from `rust-toolchain.toml` through rustup. The flake is optional:
`nix build` gives the package, `nix develop` a shell with the Mosquitto client
tools. As a flake input with home-manager:

```nix
inputs.wattwatch.url = "github:VolanDeVovan/wattwatch";

imports = [ inputs.wattwatch.homeManagerModules.default ];
services.wattwatch = {
  enable = true;
  settings = {
    broker = { host = "192.168.0.1"; username = "wattwatch"; password_file = "/run/secrets/wattwatch-mqtt"; };
    device = [ { name = "pc"; label = "PC"; type = "ecoflow"; serial = "MR51…"; } ];
  };
};
```

## Use

```
wattwatch run [-c config.toml]      the daemon
wattwatch status [--json]           current state of every device
wattwatch watch                     a JSON snapshot per line on every change
wattwatch capture -o dev.json       stand in for the vendor broker once, record a device's login and topics
wattwatch bridge-config dev.json…   Mosquitto bridge blocks for captured devices
wattwatch cert -o DIR               self-signed certificate for the vendor broker names
```

```
$ wattwatch status
PC (DELTA Pro 3): 99%, idle, grid, in 296 W, out 297 W
Router (RIVER 3 Plus): 64%, discharging, ON BATTERY, in 0 W, out 18 W, 7h40m left
```

The daemon serves snapshots on `$XDG_RUNTIME_DIR/wattwatch.sock`: one JSON
line on connect, then one per change. `status` and `watch` read it. A
snapshot looks like:

```json
{
  "version": 1,
  "devices": [{
    "name": "pc", "label": "PC", "type": "ecoflow",
    "serial": "MR51…", "model": "DELTA Pro 3",
    "online": true, "last_seen": 1796400000,
    "summary": {
      "soc": 98.9, "soh": 100.0,
      "input_w": 296.0, "output_w": 297.0, "battery_w": -19.0,
      "ac_in_v": 219.27, "grid": true, "state": "idle",
      "charge_remaining_min": null, "discharge_remaining_min": null,
      "charge_limit": 100, "discharge_limit": 20,
      "cell_temp_min": 27, "cell_temp_max": 29,
      "ports": { "ac_in": 296.0, "ac_out_hv": 297.0 }
    },
    "fields": { "cms_batt_soc": 98.9, "plug_in_info_ac_in_vol": 219.27, "…": "…" },
    "unknown": {}
  }]
}
```

`summary` is normalised across models; `fields` is everything the station
reported, by protobuf field name. Stations send a full report when they
connect and only changes after that, so a daemon started later fills in
fields as they change.

With `[publish] prefix = "wattwatch"` the daemon also republishes each
device's snapshot, retained, to `wattwatch/<name>/state` on the broker, for
Home Assistant and the like.

## Config

`~/.config/wattwatch/config.toml`; see [config.example.toml](config.example.toml).

## License

MIT.
