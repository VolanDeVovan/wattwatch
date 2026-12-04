# wattwatch

Local telemetry from EcoFlow power stations: a Mosquitto broker stands in for
the vendor cloud, bridges to it, and `wattwatch run` decodes what the stations
publish. README.md has the architecture, docs/router-setup.md the broker side.

- `src/device.rs` is the seam between the daemon and a kind of device: a
  `Device` holds what every kind has (name, label, telemetry, last seen) and
  a `Driver` for the rest. A new kind is a `DeviceKind` variant in
  `config.rs`, a module implementing `Driver`, and an arm in
  `device::driver`. The daemon, the state file and the socket do not change.
- `src/ecoflow/` is the one driver so far. `gen3.rs` decodes third-generation
  protobuf (header list, `pdata` XORed with the low byte of `seq` when
  `enc_type` is 1). `gen3_fields.rs` is generated from
  tolwi/hassio-ecoflow-cloud's `.proto` files (DELTA Pro 3, DELTA 3, RIVER 3):
  field number -> name -> wire type. Add a model by adding its command ids to
  `gen3::table()` and its fields to the table.
- `ecoflow/summary.rs` builds the normalised view the bar widget and `status`
  use; keep `fields` complete and put interpretation there only.
- `src/snapshot.rs` is the socket's JSON, a contract: the socket protocol is
  append-only JSON lines, and the tests in `device.rs` pin the output byte
  for byte. Bump `snapshot::VERSION` on breaking changes. The consumer is the
  DMS widget in VolanDeVovan's NixOS config (`modules/desktop/_wattwatch/`).
- `src/state.rs` keeps the last telemetry across restarts, keyed by serial;
  files written by older versions must keep loading.
- `capture` holds real credentials: never print the password, write capture
  files with mode 600.
- Rust from rust-toolchain.toml; `cargo clippy --all-targets` and `cargo test`
  clean before committing. Comments and commits in English.
