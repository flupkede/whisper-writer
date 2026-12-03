use std::error::Error;
use std::fs;

use enigo::{Enigo, Keyboard, Settings};

pub fn load_replacements() -> Vec<(String, String)> {
    let path = crate::config::replacements_path();
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            log::warn!("replacements unreadable ({e}); none applied");
            return Vec::new();
        }
    };
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (from, to) = line.split_once(',')?;
            Some((from.trim().to_string(), to.trim().to_string()))
        })
        .collect()
}

pub fn apply_replacements(text: &str, pairs: &[(String, String)]) -> String {
    let mut out = text.to_string();
    for (from, to) in pairs {
        out = out.replace(from, to);
    }
    out
}

pub struct Typer {
    enigo: enigo::Enigo,
}

impl Typer {
    pub fn new() -> Result<Self, Box<dyn Error>> {
        Ok(Typer {
            enigo: Enigo::new(&Settings::default())?,
        })
    }

    pub fn type_text(&mut self, text: &str) -> Result<(), Box<dyn Error>> {
        Ok(self.enigo.text(text)?)
    }
}
