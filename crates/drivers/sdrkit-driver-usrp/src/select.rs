//! The address of a board and the devices it selects: empty (the first one), a serial number or its last
//! characters, `#<n>` (the n-th board of the bus listing, from 0) or `@<bus>-<port path>`.

use crate::error::UsrpError;
use crate::proto::{self, FIRMWARE_MAKERS};
use sdrkit_driver_core::DriverError;
use sdrkit_driver_usb::UsbDeviceInfo;

/// The state of a listed device, from its ids and its manufacturer string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceState {
    /// The ids of the maker and the manufacturer of a running firmware.
    Running,
    /// The ids of the maker and another manufacturer: the bootloader, which read the ids from the EEPROM. It takes
    /// the firmware when it opens.
    Bootloader,
    /// The ids of the maker, and the system reports no manufacturer string: the open asks the firmware.
    Unknown,
    /// The generic ids of the USB controller chip. Only an address with its bus position opens it.
    Generic,
}

/// The state of `info`, or `None` for a device that is no board of the family.
pub fn state(info: &UsbDeviceInfo) -> Option<DeviceState> {
    if proto::is_generic_boot_id(info.vendor_id, info.product_id) {
        return Some(DeviceState::Generic);
    }
    if !proto::is_family_id(info.vendor_id, info.product_id) {
        return None;
    }
    Some(match info.manufacturer.as_deref().map(str::trim) {
        None | Some("") => DeviceState::Unknown,
        Some(m) if FIRMWARE_MAKERS.contains(&m) => DeviceState::Running,
        Some(_) => DeviceState::Bootloader,
    })
}

/// True for a device with the USB ids of the maker. The generic ids of the controller chip are not.
pub fn is_usrp(info: &UsbDeviceInfo) -> bool {
    !matches!(state(info), None | Some(DeviceState::Generic))
}

/// Which device an address selects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selector {
    /// The first board that opens.
    First,
    /// The board whose serial number is this or ends with it (compared without case).
    Serial(String),
    /// The n-th board of the bus listing, from 0.
    Index(usize),
    /// The device at this bus position (`<bus>-<port>.<port>..`), also one with the generic ids.
    Path(String),
}

impl Selector {
    /// Reads `address`, with or without the schemes `usb:` and `usrp:`.
    ///
    /// # Errors
    ///
    /// [`DriverError::Address`] for a text that is none of the forms.
    pub fn parse(address: &str) -> Result<Selector, DriverError> {
        let mut a = address.trim();
        for scheme in ["usb:", "usrp:"] {
            if let Some(rest) = a.strip_prefix(scheme) {
                a = rest.strip_prefix("//").unwrap_or(rest);
            }
        }
        if a.is_empty() {
            return Ok(Selector::First);
        }
        if let Some(n) = a.strip_prefix('#') {
            return n.parse().map(Selector::Index).map_err(|_| DriverError::Address);
        }
        if let Some(p) = a.strip_prefix('@') {
            return if p.contains('-') && !p.contains(char::is_whitespace) {
                Ok(Selector::Path(p.to_string()))
            } else {
                Err(DriverError::Address)
            };
        }
        if a.len() <= 64 && a.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Ok(Selector::Serial(a.to_ascii_lowercase()));
        }
        Err(DriverError::Address)
    }

    /// The address text of the selector, with the scheme `usrp:`.
    pub fn address(&self) -> String {
        match self {
            Selector::First => "usrp:".into(),
            Selector::Serial(s) => format!("usrp:{s}"),
            Selector::Index(n) => format!("usrp:#{n}"),
            Selector::Path(p) => format!("usrp:@{p}"),
        }
    }

    /// The selector that finds `info` again after a re-plug: the serial number of a running firmware, else the bus
    /// position. The bootloader shows another serial number than the firmware, so it is pinned by its position.
    pub fn pinned(info: &UsbDeviceInfo) -> Selector {
        match info.serial.as_deref().filter(|s| !s.is_empty()) {
            Some(s) if state(info) == Some(DeviceState::Running) => Selector::Serial(s.to_ascii_lowercase()),
            _ => Selector::Path(info.path()),
        }
    }

    /// True if `info` is a device this selector names, without the order of the listing.
    pub fn matches(&self, info: &UsbDeviceInfo) -> bool {
        match self {
            Selector::First | Selector::Index(_) => is_usrp(info),
            Selector::Path(p) => state(info).is_some() && info.path() == *p,
            Selector::Serial(s) => {
                is_usrp(info)
                    && info
                        .serial
                        .as_deref()
                        .is_some_and(|x| x.to_ascii_lowercase().ends_with(s.as_str()))
            }
        }
    }
}

/// The devices of `list` that `sel` selects, in the order to try them.
///
/// # Errors
///
/// [`UsrpError::NotFound`] if none matches, [`UsrpError::Ambiguous`] for a serial number that matches several
/// boards and none of them exactly.
pub fn find(list: &[UsbDeviceInfo], sel: &Selector) -> Result<Vec<UsbDeviceInfo>, UsrpError> {
    let found: Vec<UsbDeviceInfo> = match sel {
        Selector::Index(n) => list
            .iter()
            .filter(|d| is_usrp(d))
            .nth(*n)
            .cloned()
            .into_iter()
            .collect(),
        Selector::Serial(s) => {
            let m: Vec<UsbDeviceInfo> = list.iter().filter(|d| sel.matches(d)).cloned().collect();
            if m.len() > 1 {
                let exact: Vec<UsbDeviceInfo> = m
                    .iter()
                    .filter(|d| d.serial.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(s)))
                    .cloned()
                    .collect();
                if exact.len() != 1 {
                    return Err(UsrpError::Ambiguous(m.len()));
                }
                exact
            } else {
                m
            }
        }
        _ => list.iter().filter(|d| sel.matches(d)).cloned().collect(),
    };
    if found.is_empty() {
        return Err(UsrpError::NotFound);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdrkit_driver_usb::UsbId;

    fn dev(id: u64, vid: u16, pid: u16, maker: &str, serial: &str, ports: &[u8]) -> UsbDeviceInfo {
        let mut d = UsbDeviceInfo::new(UsbId(id), vid, pid);
        d.manufacturer = Some(maker.into()).filter(|s: &String| !s.is_empty());
        d.serial = Some(serial.into()).filter(|s: &String| !s.is_empty());
        d.bus = "1".into();
        d.ports = ports.to_vec();
        d
    }

    #[test]
    fn addresses_parse_in_every_form() {
        assert_eq!(Selector::parse("usb:usrp:"), Ok(Selector::First));
        assert_eq!(Selector::parse("usrp:#1"), Ok(Selector::Index(1)));
        assert_eq!(Selector::parse("@2-1.4"), Ok(Selector::Path("2-1.4".into())));
        assert_eq!(
            Selector::parse("usrp:3XYZ0001"),
            Ok(Selector::Serial("3xyz0001".into()))
        );
        assert_eq!(Selector::parse("not a serial"), Err(DriverError::Address));
    }

    #[test]
    fn the_generic_ids_open_only_by_position() {
        let list = vec![
            dev(1, 0x04B4, 0x00F3, "Cypress", "", &[2]),
            dev(2, 0x2500, 0x0020, "Cypress", "0000000004BE", &[3]),
            dev(3, 0x2500, 0x0022, "Ettus Research LLC", "3XYZ0001", &[4]),
            dev(4, 0x0bda, 0x2838, "Realtek", "1", &[5]),
        ];
        let ids = |s: &Selector| find(&list, s).map(|v| v.iter().map(|d| d.id.0).collect::<Vec<_>>());
        assert_eq!(ids(&Selector::First), Ok(vec![2, 3]));
        assert_eq!(ids(&Selector::Index(1)), Ok(vec![3]));
        assert_eq!(ids(&Selector::Path("1-2".into())), Ok(vec![1]));
        assert_eq!(ids(&Selector::Path("1-5".into())), Err(UsrpError::NotFound));
        assert_eq!(ids(&Selector::Serial("0001".into())), Ok(vec![3]));
        assert_eq!(state(&list[1]), Some(DeviceState::Bootloader));
        assert_eq!(Selector::pinned(&list[1]), Selector::Path("1-3".into()));
        assert_eq!(Selector::pinned(&list[2]), Selector::Serial("3xyz0001".into()));
    }
}
