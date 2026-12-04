# wattwatch

Local telemetry from EcoFlow power stations: a Mosquitto broker stands in for
the vendor cloud, bridges to it, and `wattwatch run` decodes what the stations
publish. README.md has the architecture, docs/router-setup.md the broker side.

- `src/ecoflow/` decodes third-generation protobuf (header list, `pdata` XORed
  with the low byte of `seq` when `enc_type` is 1). `gen3_fields.rs` is
  generated from tolwi/hassio-ecoflow-cloud's `.proto` files (DELTA Pro 3,
  DELTA 3, RIVER 3): field number -> name -> wire type. Add a model by adding
  its command ids to `table()` and its fields to the table.
- `summary()` is the normalised view the bar widget and `status` use; keep
  `fields` complete and put interpretation in `summary()` only.
- The socket protocol is append-only JSON lines; bump `Snapshot.version` on
  breaking changes. The consumer is the DMS widget in VolanDeVovan's NixOS
  config (`modules/desktop/_wattwatch/`).
- `capture` holds real credentials: never print the password, write capture
  files with mode 600.
- Rust from rust-toolchain.toml; `cargo clippy --all-targets` and `cargo test`
  clean before committing. Comments and commits in English.
