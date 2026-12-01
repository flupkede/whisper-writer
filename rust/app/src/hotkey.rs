use global_hotkey::hotkey::{Code, HotKey, Modifiers};

/// Parse a config.yaml combo like "f9" or "ctrl+shift+space".
pub fn parse(spec: &str) -> Result<HotKey, String> {
    let mut mods = Modifiers::empty();
    let mut key: Option<Code> = None;
    for part in spec.split('+') {
        match part.trim() {
            "ctrl" | "control" => mods |= Modifiers::CONTROL,
            "shift" => mods |= Modifiers::SHIFT,
            "alt" => mods |= Modifiers::ALT,
            "meta" | "cmd" | "super" | "win" => mods |= Modifiers::META,
            other => {
                if key.is_some() {
                    return Err(format!("multiple keys in '{spec}'"));
                }
                key = Some(parse_code(other).ok_or_else(|| format!("unsupported key '{other}'"))?);
            }
        }
    }
    let key = key.ok_or_else(|| format!("no key in '{spec}'"))?;
    Ok(HotKey::new(
        if mods.is_empty() { None } else { Some(mods) },
        key,
    ))
}

fn parse_code(s: &str) -> Option<Code> {
    let named = match s {
        "space" => "Space",
        "enter" | "return" => "Enter",
        "tab" => "Tab",
        "esc" | "escape" => "Escape",
        "backspace" => "Backspace",
        "delete" | "del" => "Delete",
        "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        other => other,
    };
    // keyboard-types parses its serialized names: F-keys and letters as
    // "F9"/"KeyA"; normalize accordingly.
    let name = if named.len() == 1 {
        format!("Key{}", named.to_uppercase())
    } else if named.starts_with('f') && named[1..].chars().all(|c| c.is_ascii_digit()) {
        named.to_uppercase()
    } else {
        named.to_string()
    };
    name.parse().ok()
}
