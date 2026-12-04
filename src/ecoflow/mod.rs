//! EcoFlow power stations as they talk to their cloud broker.
//!
//! A station publishes to `/sys/<product>/<serial>/thing/property/post` (and a
//! few sibling topics). Third-generation stations (DELTA Pro 3, DELTA 3,
//! RIVER 3) send protobuf, decoded by [`gen3`]; [`summary`] interprets the
//! decoded fields.

mod gen3;
mod gen3_fields;
mod summary;

use anyhow::Result;
// gen3_fields.rs is generated and names the type as `super::Kind`.
use gen3::Kind;

use crate::device::{Driver, Fields, Telemetry};
use crate::snapshot::Summary;

/// One station, as configured by `type = "ecoflow"`.
pub struct Station {
    serial: String,
    model: Option<String>,
    topic_filter: String,
}

impl Station {
    /// `model` overrides the name guessed from the serial number.
    pub fn new(serial: &str, model: Option<&str>) -> Self {
        Self {
            serial: serial.to_owned(),
            model: model.or_else(|| model_name(serial)).map(str::to_owned),
            topic_filter: format!("/sys/+/{serial}/#"),
        }
    }
}

impl Driver for Station {
    fn kind(&self) -> &'static str {
        "ecoflow"
    }

    fn serial(&self) -> &str {
        &self.serial
    }

    fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    fn topic_filter(&self) -> &str {
        &self.topic_filter
    }

    fn ingest(&self, payload: &[u8], telemetry: &mut Telemetry) -> Result<()> {
        gen3::ingest(payload, telemetry)
    }

    fn summary(&self, fields: &Fields) -> Summary {
        summary::summarise(fields)
    }
}

/// Model name from the serial number's prefix, where we know it.
fn model_name(serial: &str) -> Option<&'static str> {
    // Third-generation power stations, from rabits/ha-ef-ble's device table.
    const PREFIXES: &[(&str, &str)] = &[
        ("MR51", "DELTA Pro 3"),
        ("MR53", "DELTA Pro 3E"),
        ("P231", "DELTA 3"),
        ("P351", "DELTA 3 Plus"),
        ("D3N1", "DELTA 3 Max"),
        ("D3M1", "DELTA 3 Max Plus"),
        ("D751", "DELTA 3 Ultra"),
        ("D511", "DELTA 3 Ultra Plus"),
        ("PR11", "DELTA 3 1000 Air"),
        ("PR12", "DELTA 3 1000 Air"),
        ("PR21", "DELTA 3 2000 Air"),
        ("R631", "RIVER 3 Plus"),
        ("R634", "RIVER 3 Plus"),
        ("R635", "RIVER 3 Plus Wireless"),
        ("R651", "RIVER 3"),
        ("R653", "RIVER 3"),
        ("R654", "RIVER 3 UPS"),
        ("R655", "RIVER 3 UPS"),
    ];
    PREFIXES.iter().find(|(prefix, _)| serial.starts_with(prefix)).map(|(_, model)| *model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_model_unless_told() {
        assert_eq!(Station::new("MR51ZXXXXXXXXXXX", None).model(), Some("DELTA Pro 3"));
        assert_eq!(Station::new("R631ZXXXXXXXXXXX", None).model(), Some("RIVER 3 Plus"));
        assert_eq!(Station::new("R631ZXXXXXXXXXXX", Some("Mine")).model(), Some("Mine"));
        assert_eq!(Station::new("ZZZZ", None).model(), None);
    }

    #[test]
    fn subscribes_to_every_product_topic_of_the_serial() {
        assert_eq!(Station::new("SN", None).topic_filter(), "/sys/+/SN/#");
    }
}
