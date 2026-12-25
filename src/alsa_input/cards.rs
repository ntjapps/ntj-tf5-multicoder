//! Which devices there are, and what they are called. Taken from the lists in `/proc/asound`: reading them disturbs no
//! other program, and works for a user who may not open the devices and must be told so.

use std::collections::HashMap;
use std::fs;

use anyhow::bail;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// For the user: the short name, or the full one when several devices share the short one.
    pub name: String,
    short: String,
    /// With the place of the device, so that it is never the same for two.
    pub full: String,
    pub address: String,
    /// Its controls, which every program may open at any time.
    pub control: String,
}

pub fn list() -> Vec<Device> {
    let read = |path| fs::read(path).map(|text| String::from_utf8_lossy(&text).into_owned()).unwrap_or_default();
    parse(&read("/proc/asound/cards"), &read("/proc/asound/pcm"))
}

/// The device of this name. The full name is understood too when the other device of that name is gone. `last` is the full
/// name of the device last opened by this name: a second one that is plugged in during a recording must not stand in the
/// way of opening the first one again.
pub fn find<'a>(devices: &'a [Device], name: &str, last: Option<&str>) -> anyhow::Result<&'a Device> {
    if let Some(device) = devices.iter().find(|d| d.name == name || d.full == name) {
        return Ok(device);
    }
    if let Some(device) = devices.iter().find(|d| d.short == name && Some(&*d.full) == last) {
        return Ok(device);
    }
    if devices.iter().any(|d| d.short == name) {
        bail!("several devices have this name; choose one of them in the list");
    }
    // Also after one of two was moved to another socket: which one it is cannot be known.
    bail!("the device was not found. Is it on and connected?")
}

struct Card {
    id: String,
    name: String,
    /// The USB socket, which stays the same after a restart; the number and the id of a card may not.
    socket: Option<String>,
}

fn parse(cards: &str, pcms: &str) -> Vec<Device> {
    let cards = parse_cards(cards);
    let inputs: Vec<(u32, u32, &str)> = pcms.lines().filter_map(parse_input).collect();
    let mut devices: Vec<Device> = inputs
        .iter()
        .filter_map(|&(number, device, title)| {
            let card = cards.get(&number)?;
            let several = inputs.iter().filter(|(n, ..)| *n == number).count() > 1;
            let place = card.socket.as_ref().unwrap_or(&card.id);
            let (short, full) = if several {
                let short = format!("{}: {title}", card.name);
                let full = format!("{short} ({place}, {device})");
                (short, full)
            } else {
                (card.name.clone(), format!("{} ({place})", card.name))
            };
            Some(Device {
                name: String::new(),
                short,
                full,
                address: format!("hw:CARD={},DEV={device}", card.id),
                control: format!("/dev/snd/controlC{number}"),
            })
        })
        .collect();
    let mut uses = HashMap::new();
    for device in &devices {
        *uses.entry(device.short.clone()).or_insert(0) += 1;
    }
    for device in &mut devices {
        device.name = if uses[&device.short] == 1 { device.short.clone() } else { device.full.clone() };
    }
    devices
}

/// Two lines per card: ` 1 [TF             ]: USB-Audio - Yamaha TF`, then its long name.
fn parse_cards(text: &str) -> HashMap<u32, Card> {
    let mut cards = HashMap::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let Some((number, id, name)) = parse_card(line) else { continue };
        let long = lines.next_if(|next| parse_card(next).is_none()).unwrap_or_default().trim();
        let (title, place) = long.split_once(" at ").unwrap_or((long, ""));
        // The short name of a USB device often leaves out its maker, who is the first word of the long one.
        let maker = title.split(' ').next().unwrap_or_default().to_lowercase();
        let name = if place.starts_with("usb-") && !name.to_lowercase().contains(&maker) { title } else { name };
        let name = if name.is_empty() { id } else { name };
        let socket = place.split(',').next().filter(|place| place.starts_with("usb-")).map(str::to_owned);
        cards.insert(number, Card { id: id.to_owned(), name: name.to_owned(), socket });
    }
    cards
}

fn parse_card(line: &str) -> Option<(u32, &str, &str)> {
    let (number, rest) = line.split_once('[')?;
    let (id, rest) = rest.split_once("]:")?;
    let name = rest.split_once(" - ").map_or("", |(_driver, name)| name);
    Some((number.trim().parse().ok()?, id.trim(), name.trim()))
}

/// `01-00: USB Audio : USB Audio : playback 1 : capture 1`: card, device and title of a device with inputs.
fn parse_input(line: &str) -> Option<(u32, u32, &str)> {
    let (address, rest) = line.split_once(": ")?;
    let (card, device) = address.split_once('-')?;
    let (texts, _count) = rest.rsplit_once(" : capture ")?;
    let texts = texts.rsplit_once(" : playback ").map_or(texts, |(texts, _count)| texts);
    let title = texts.split(" : ").map(str::trim).find(|text| !text.is_empty()).unwrap_or("Input");
    Some((card.parse().ok()?, device.parse().ok()?, title))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARDS: &str = "\
 0 [PCH            ]: HDA-Intel - HDA Intel PCH
                      HDA Intel PCH at 0xf7d10000 irq 32
 1 [TF             ]: USB-Audio - Yamaha TF
                      Yamaha Corporation Yamaha TF at usb-0000:00:14.0-2, high speed
 2 [USB            ]: USB-Audio - Scarlett 2i2 USB
                      Focusrite Scarlett 2i2 USB at usb-0000:00:14.0-3, high speed
";
    const PCMS: &str = "\
00-00: ALC257 Analog : ALC257 Analog : playback 1 : capture 1
00-02: ALC257 Alt Analog : ALC257 Alt Analog : capture 1
00-03: HDMI 0 : HDMI 0 : playback 1
01-00: USB Audio : USB Audio : playback 1 : capture 1
02-00: USB Audio : USB Audio : playback 1 : capture 1
";

    fn names(devices: &[Device]) -> Vec<&str> {
        devices.iter().map(|d| d.name.as_str()).collect()
    }

    #[test]
    fn only_devices_with_inputs_are_listed_and_addressed_by_card_id() {
        let devices = parse(CARDS, PCMS);
        assert_eq!(
            names(&devices),
            [
                "HDA Intel PCH: ALC257 Analog",
                "HDA Intel PCH: ALC257 Alt Analog",
                "Yamaha TF",
                "Focusrite Scarlett 2i2 USB"
            ]
        );
        assert_eq!(find(&devices, "Yamaha TF", None).unwrap().address, "hw:CARD=TF,DEV=0");
        assert_eq!(find(&devices, "HDA Intel PCH: ALC257 Alt Analog", None).unwrap().address, "hw:CARD=PCH,DEV=2");
        assert_eq!(find(&devices, "Yamaha TF", None).unwrap().control, "/dev/snd/controlC1");
        assert!(find(&devices, "Yamaha", None).unwrap_err().to_string().contains("not found"));
    }

    fn two(first: &str, second: &str) -> Vec<Device> {
        let cards = format!(
            " 0 [{first}]: USB-Audio - Yamaha TF\n  Yamaha Corporation Yamaha TF at usb-0000:00:14.0-2, high speed\n \
             1 [{second}]: USB-Audio - Yamaha TF\n  Yamaha Corporation Yamaha TF at usb-0000:00:14.0-5, high speed\n"
        );
        parse(&cards, "00-00: USB Audio : USB Audio : capture 1\n01-00: USB Audio : USB Audio : capture 1\n")
    }

    #[test]
    fn two_devices_of_one_name_are_told_apart_by_their_socket() {
        let devices = two("TF", "TF_1");
        assert_eq!(names(&devices), ["Yamaha TF (usb-0000:00:14.0-2)", "Yamaha TF (usb-0000:00:14.0-5)"]);
        assert_eq!(find(&devices, "Yamaha TF (usb-0000:00:14.0-5)", None).unwrap().address, "hw:CARD=TF_1,DEV=0");
        // The system found them in the other order.
        assert_eq!(
            find(&two("TF_1", "TF"), "Yamaha TF (usb-0000:00:14.0-5)", None).unwrap().address,
            "hw:CARD=TF,DEV=0"
        );
        assert!(find(&devices, "Yamaha TF", None).unwrap_err().to_string().contains("several"));
        // The second one came after the first was opened by its short name.
        let last = Some("Yamaha TF (usb-0000:00:14.0-5)");
        assert_eq!(find(&devices, "Yamaha TF", last).unwrap().address, "hw:CARD=TF_1,DEV=0");
        assert!(find(&devices, "Yamaha TF", Some("Yamaha TF (usb-0000:00:14.0-7)")).is_err());
        // The other one was unplugged.
        assert_eq!(find(&devices[..1], "Yamaha TF (usb-0000:00:14.0-2)", None).unwrap().address, "hw:CARD=TF,DEV=0");
    }

    #[test]
    fn a_system_without_devices_has_an_empty_list() {
        assert!(parse("--- no soundcards ---\n", "").is_empty());
        assert!(parse("", "nonsense\n01-xx: a : b : capture 1\n05-00: a : b : capture 1\n").is_empty());
    }
}
