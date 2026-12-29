//! The address of an RSPduo and the devices it selects: empty (the first one), a serial number or its last
//! characters, `#<n>` (the n-th RSPduo of the bus listing, from 0) or `@<bus>-<port path>`.

use crate::error::SdrplayError;
use crate::proto::{PRODUCT_RSPDUO, RELEASE_COLD, RELEASE_READY, VENDOR_ID};
use sdrkit_driver_core::DriverError;
use sdrkit_driver_usb::UsbDeviceInfo;

/// The state of a listed RSPduo, from its device version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceState {
    /// No firmware: it takes the upload when it opens.
    Cold,
    /// Firmware loaded.
    Ready,
    /// The system does not give the device version; the device is opened as ready.
    Unknown,
}

/// The state of `info` if it is an RSPduo the driver takes: product 0x3020 at version 0x0200 or 0x0208, or at
/// version 0 on a system that does not give it.
pub fn state(info: &UsbDeviceInfo) -> Option<DeviceState> {
    if info.vendor_id != VENDOR_ID || info.product_id != PRODUCT_RSPDUO {
        return None;
    }
    match info.release {
        RELEASE_COLD => Some(DeviceState::Cold),
        RELEASE_READY => Some(DeviceState::Ready),
        0 => Some(DeviceState::Unknown),
        _ => None,
    }
}

/// True for an RSPduo of a state the driver takes.
pub fn is_rspduo(info: &UsbDeviceInfo) -> bool {
    state(info).is_some()
}

/// Which device an address selects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selector {
    /// The first RSPduo that opens.
    First,
    /// The RSPduo whose serial number is this or ends with it (compared without case).
    Serial(String),
    /// The n-th RSPduo of the bus listing, from 0.
    Index(usize),
    /// The RSPduo at this bus position (`<bus>-<port>.<port>..`).
    Path(String),
}

impl Selector {
    /// Reads `address`, with or without the schemes `usb:` and `sdrplay:`.
    ///
    /// # Errors
    ///
    /// [`DriverError::Address`] for a text that is none of the forms.
    pub fn parse(address: &str) -> Result<Selector, DriverError> {
        let mut a = address.trim();
        for scheme in ["usb:", "sdrplay:"] {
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

    /// The address text of the selector, with the scheme `sdrplay:`.
    pub fn address(&self) -> String {
        match self {
            Selector::First => "sdrplay:".into(),
            Selector::Serial(s) => format!("sdrplay:{s}"),
            Selector::Index(n) => format!("sdrplay:#{n}"),
            Selector::Path(p) => format!("sdrplay:@{p}"),
        }
    }

    /// The selector that finds `info` again after a re-plug or a restart: its serial number, else its bus position.
    pub fn pinned(info: &UsbDeviceInfo) -> Selector {
        match info.serial.as_deref().filter(|s| !s.is_empty()) {
            Some(s) => Selector::Serial(s.to_ascii_lowercase()),
            None => Selector::Path(info.path()),
        }
    }

    /// True if `info` is the device of a pinned selector.
    pub fn matches(&self, info: &UsbDeviceInfo) -> bool {
        match self {
            Selector::First | Selector::Index(_) => true,
            Selector::Path(p) => info.path() == *p,
            Selector::Serial(s) => info
                .serial
                .as_deref()
                .is_some_and(|x| x.to_ascii_lowercase().ends_with(s.as_str())),
        }
    }
}

/// The devices of `list` that `sel` selects, in the order to try them.
///
/// # Errors
///
/// [`SdrplayError::NotFound`] if none matches, [`SdrplayError::Ambiguous`] for a serial number that matches several
/// devices and none of them exactly.
pub fn find(list: &[UsbDeviceInfo], sel: &Selector) -> Result<Vec<UsbDeviceInfo>, SdrplayError> {
    let units: Vec<&UsbDeviceInfo> = list.iter().filter(|d| is_rspduo(d)).collect();
    let found: Vec<UsbDeviceInfo> = match sel {
        Selector::Index(n) => units.get(*n).map(|d| (*d).clone()).into_iter().collect(),
        Selector::Serial(s) => {
            let m: Vec<UsbDeviceInfo> = units.iter().filter(|d| sel.matches(d)).map(|d| (*d).clone()).collect();
            if m.len() > 1 {
                let exact: Vec<UsbDeviceInfo> = m
                    .iter()
                    .filter(|d| d.serial.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(s)))
                    .cloned()
                    .collect();
                if exact.len() != 1 {
                    return Err(SdrplayError::Ambiguous(m.len()));
                }
                exact
            } else {
                m
            }
        }
        _ => units.iter().filter(|d| sel.matches(d)).map(|d| (*d).clone()).collect(),
    };
    if found.is_empty() {
        return Err(SdrplayError::NotFound);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdrkit_driver_usb::UsbId;

    fn dev(id: u64, release: u16, serial: &str, ports: &[u8]) -> UsbDeviceInfo {
        let mut d = UsbDeviceInfo::new(UsbId(id), VENDOR_ID, PRODUCT_RSPDUO);
        d.release = release;
        d.serial = Some(serial.into()).filter(|s: &String| !s.is_empty());
        d.bus = "1".into();
        d.ports = ports.to_vec();
        d
    }

    #[test]
    fn addresses_parse_in_every_form() {
        assert_eq!(Selector::parse(""), Ok(Selector::First));
        assert_eq!(Selector::parse("usb:sdrplay:"), Ok(Selector::First));
        assert_eq!(Selector::parse("sdrplay:#1"), Ok(Selector::Index(1)));
        assert_eq!(Selector::parse("@2-1.4"), Ok(Selector::Path("2-1.4".into())));
        assert_eq!(Selector::parse("sdrplay:24AB0C17"), Ok(Selector::Serial("24ab0c17".into())));
        assert_eq!(Selector::parse("#x"), Err(DriverError::Address));
        assert_eq!(Selector::parse("not a serial"), Err(DriverError::Address));
    }

    #[test]
    fn selectors_find_their_devices() {
        let list = vec![
            UsbDeviceInfo::new(UsbId(9), 0x0bda, 0x2838),
            dev(1, RELEASE_COLD, "24ab0c17", &[2]),
            dev(2, RELEASE_READY, "24ab9917", &[3, 1]),
            dev(3, 0x0300, "77", &[4]),
        ];
        let ids = |s: &Selector| find(&list, s).map(|v| v.iter().map(|d| d.id.0).collect::<Vec<_>>());
        assert_eq!(ids(&Selector::First), Ok(vec![1, 2]));
        assert_eq!(ids(&Selector::Index(1)), Ok(vec![2]));
        assert_eq!(ids(&Selector::Path("1-3.1".into())), Ok(vec![2]));
        assert_eq!(ids(&Selector::Serial("0c17".into())), Ok(vec![1]));
        assert_eq!(ids(&Selector::Serial("17".into())), Err(SdrplayError::Ambiguous(2)));
        assert_eq!(ids(&Selector::Serial("77".into())), Err(SdrplayError::NotFound));
        assert_eq!(state(&list[3]), None);
        assert_eq!(Selector::pinned(&dev(4, 0, "", &[5])), Selector::Path("1-5".into()));
    }
}
