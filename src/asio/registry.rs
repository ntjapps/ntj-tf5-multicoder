//! The installed drivers: `HKLM\SOFTWARE\ASIO\<name>`, value `CLSID`.

use anyhow::Context;
use windows_registry::{CLASSES_ROOT, Key, LOCAL_MACHINE};
use windows_sys::Win32::System::Com::CLSIDFromString;
use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows_sys::core::GUID;

const ROOT: &str = r"SOFTWARE\ASIO";

pub fn names() -> Vec<String> {
    let Ok(root) = LOCAL_MACHINE.open(ROOT) else { return Vec::new() };
    let Ok(keys) = root.keys() else { return Vec::new() };
    keys.filter(|name| class_id(&root, name).is_ok()).collect()
}

/// The class id of one driver.
pub fn find(name: &str) -> anyhow::Result<GUID> {
    let root = LOCAL_MACHINE.open(ROOT).context("no ASIO driver is installed")?;
    class_id(&root, name)
}

/// The file of one driver.
pub fn file(name: &str) -> anyhow::Result<String> {
    let class = class_text(&LOCAL_MACHINE.open(ROOT)?, name)?;
    let path = CLASSES_ROOT
        .open(format!(r"CLSID\{class}\InprocServer32"))
        .and_then(|key| key.get_string(""))
        .context("the registry does not say where the file of this driver is")?;
    Ok(expand(path.trim().trim_matches('"')))
}

/// Replaces variables such as `%SystemRoot%`.
fn expand(path: &str) -> String {
    let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let mut full = [0u16; 1024];
    // SAFETY: a terminated string, and a buffer of the stated length.
    let length = unsafe { ExpandEnvironmentStringsW(wide.as_ptr(), full.as_mut_ptr(), full.len() as u32) } as usize;
    if (1..=full.len()).contains(&length) { String::from_utf16_lossy(&full[..length - 1]) } else { path.to_owned() }
}

fn class_text(root: &Key, name: &str) -> anyhow::Result<String> {
    root.open(name).and_then(|key| key.get_string("CLSID")).context("this driver is not installed")
}

fn class_id(root: &Key, name: &str) -> anyhow::Result<GUID> {
    let wide: Vec<u16> = class_text(root, name)?.encode_utf16().chain([0]).collect();
    let mut id = GUID::from_u128(0);
    // SAFETY: a terminated string and a place for the result.
    let result = unsafe { CLSIDFromString(wide.as_ptr(), &mut id) };
    anyhow::ensure!(result >= 0, "the registry entry of this driver is damaged");
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables_in_a_path_are_replaced() {
        let root = std::env::var("SystemRoot").expect("Windows sets it");
        assert_eq!(expand(r"%SystemRoot%\system32\driver.dll"), format!(r"{root}\system32\driver.dll"));
        assert_eq!(expand(r"C:\Program Files\driver.dll"), r"C:\Program Files\driver.dll");
    }
}
