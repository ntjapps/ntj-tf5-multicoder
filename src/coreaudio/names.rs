//! Names of devices as the user sees them and the settings remember them.
//!
//! macOS knows a device by its UID, which nobody can read, and which may change with the USB port. So a device goes by
//! its plain name, and only devices that share one get a mark made from the UID. Both forms are always understood: the
//! mark comes and goes in the list with the second device, but a remembered name keeps its meaning.

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Device {
    /// Core Audio's number for it, valid until it is unplugged.
    pub id: u32,
    pub name: String,
    pub uid: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NotFound {
    Missing,
    /// Several devices have this name, and nothing says which one is meant.
    Several,
}

impl Device {
    fn marked(&self) -> String {
        // FNV-1a: the same in every version of this program, which the hashers of Rust do not promise.
        let hash = self.uid.bytes().fold(0x811c_9dc5_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
        format!("{} ({:06x})", self.name, hash & 0xff_ffff)
    }
}

pub(super) fn visible(devices: &[Device]) -> Vec<String> {
    let shared = |name: &str| devices.iter().filter(|d| d.name == name).count() > 1;
    devices.iter().map(|d| if shared(&d.name) { d.marked() } else { d.name.clone() }).collect()
}

/// The device meant by a name from `visible`, now or earlier. `last_uid` is the device last opened by this name: a
/// second one that is plugged in during a recording must not stand in the way of opening the first one again.
pub(super) fn find<'a>(wanted: &str, devices: &'a [Device], last_uid: Option<&str>) -> Result<&'a Device, NotFound> {
    let mut plain = devices.iter().filter(|d| d.name == wanted);
    match (plain.next(), plain.next()) {
        (Some(device), None) => Ok(device),
        (Some(_), Some(_)) => {
            devices.iter().find(|d| d.name == wanted && Some(&*d.uid) == last_uid).ok_or(NotFound::Several)
        }
        (None, _) => devices.iter().find(|d| d.marked() == wanted).ok_or(NotFound::Missing),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: u32, name: &str, uid: &str) -> Device {
        Device { id, name: name.into(), uid: uid.into() }
    }

    #[test]
    fn only_devices_that_share_a_name_are_marked() {
        let all = [device(1, "Yamaha TF", "usb:1"), device(2, "Mic", "a"), device(3, "Yamaha TF", "usb:2")];
        let names = visible(&all);
        assert_eq!(names[1], "Mic");
        assert!(names[0].starts_with("Yamaha TF (") && names[2].starts_with("Yamaha TF ("));
        assert_ne!(names[0], names[2]);
        for (name, device) in names.iter().zip(&all) {
            assert_eq!(find(name, &all, None), Ok(device));
        }
        assert_eq!(visible(&all[..2]), ["Yamaha TF", "Mic"]);
    }

    #[test]
    fn a_remembered_name_keeps_its_meaning_when_a_twin_comes_or_goes() {
        let both = [device(1, "Yamaha TF", "usb:1"), device(2, "Yamaha TF", "usb:2")];
        let marked = visible(&both);
        assert_eq!(find(&marked[1], &both[1..], None), Ok(&both[1]));
        assert_eq!(
            find(&marked[1], &both[..1], None),
            Err(NotFound::Missing),
            "the twin is not the one that was meant"
        );
        assert_eq!(find("Yamaha TF", &both, None), Err(NotFound::Several));
        assert_eq!(find("Yamaha TF", &both, Some("usb:2")), Ok(&both[1]));
        assert_eq!(find("Yamaha TF", &both[..1], Some("usb:2")), Ok(&both[0]), "another USB port, another UID");
        assert_eq!(find("Yamaha", &both, None), Err(NotFound::Missing));
    }

    #[test]
    fn the_mark_is_the_same_in_every_version() {
        assert_eq!(device(1, "X", "a").marked(), "X (0c292c)");
    }
}
