//! How to recognise a Square Golf unit, and which model it is.

use super::clubs::Model;
use super::protocol;
use crate::ble::{DeviceFilter, ManufacturerDataMatch};
use btleplug::api::PeripheralProperties;

/// Reserved for tests, so it means nothing without the model code.
const COMPANY_ID: u16 = 0xFFFF;
/// Advertised by the Omni as `0300A`.
const OMNI_MODEL_CODE: &[u8] = b"0300A";
/// The Omni's own device name. Systems that connected to it before can show
/// this instead of the advertised `SquareGolf(XXXX)`.
const OMNI_DEVICE_NAME: &str = "SGO300A";

/// Needed to work with the unit at all.
pub const REQUIRED: [uuid::Uuid; 2] = [protocol::COMMAND, protocol::EVENT];

pub fn filter() -> DeviceFilter {
    DeviceFilter {
        service_uuids: &[protocol::SERVICE],
        characteristic_uuids: &REQUIRED,
        name_prefixes: &["SquareGolf", OMNI_DEVICE_NAME],
        name_fragments: &["SquareGolf"],
        manufacturer_data: &[ManufacturerDataMatch {
            company_id: COMPANY_ID,
            data_prefix: OMNI_MODEL_CODE,
        }],
        ..DeviceFilter::default()
    }
}

/// The Omni advertises its model code, everything else is a Home.
pub fn advertised_model(props: &PeripheralProperties) -> Model {
    let has_code = props.manufacturer_data.values().any(|data| {
        data.windows(OMNI_MODEL_CODE.len())
            .any(|window| window == OMNI_MODEL_CODE)
    });
    let name = props.local_name.as_deref().unwrap_or_default();
    if has_code || name.contains(OMNI_DEVICE_NAME) {
        Model::Omni
    } else {
        Model::Home
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ble::MatchStrength;

    fn advert(name: &str, data: Option<&[u8]>) -> PeripheralProperties {
        let mut props = PeripheralProperties {
            local_name: Some(name.to_string()),
            ..PeripheralProperties::default()
        };
        if let Some(data) = data {
            props.manufacturer_data.insert(COMPANY_ID, data.to_vec());
        }
        props
    }

    #[test]
    fn recognises_units_and_tells_the_models_apart() {
        let home = advert("SquareGolf(AB12)", Some(b"0100"));
        let omni = advert("SquareGolf(CD01)", Some(b"0300A"));
        let omni_by_name = advert("SGO300A", None);
        for (props, model) in [
            (&home, Model::Home),
            (&omni, Model::Omni),
            (&omni_by_name, Model::Omni),
        ] {
            let strength = filter().classify(props, "id").expect("a candidate");
            assert!(strength.is_confident());
            assert_eq!(advertised_model(props), model);
        }
        let service_only = PeripheralProperties {
            services: vec![protocol::SERVICE],
            ..PeripheralProperties::default()
        };
        assert_eq!(
            filter().classify(&service_only, "id"),
            Some(MatchStrength::ServiceUuid)
        );
    }

    #[test]
    fn leaves_other_devices_alone() {
        for props in [
            advert("MLM2-ABC123", None),
            advert("BlueZ 5.79", None),
            advert("Test Gadget", Some(b"0200")),
        ] {
            assert_eq!(filter().classify(&props, "id"), None);
        }
    }
}
