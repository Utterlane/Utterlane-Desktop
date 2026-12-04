use super::*;

const LOCK_KEYS: &[u32] = &[0xffe5, 0xffe6, 0xff7f, 0xff14];

pub(in super::super) fn paste_keys(conn: &RustConnection) -> io::Result<(u8, u8)> {
    let layout = Layout::read(conn)?;
    let locks = layout.modifier(LOCK_KEYS);
    if !paste_modifiers_safe(layout.effective_modifiers, layout.held_or_latched, locks) {
        return Err(io::Error::other("A modifier is active; use the clipboard manually"));
    }
    let keycode = |symbols: &[u32], mods| {
        layout.keys.iter().enumerate().find_map(|(index, key)| {
            symbols.contains(&layout.symbol(key, mods)?)
                .then(|| layout.first.checked_add(u8::try_from(index).ok()?))
                .flatten()
        })
    };
    const CONTROL: &[u32] = &[0xffe3, 0xffe4];
    let mask = layout.modifier(CONTROL);
    let control = keycode(CONTROL, 0);
    let letter = keycode(&[u32::from(b'v'), u32::from(b'V')], mask | layout.effective_modifiers);
    control.zip(letter).ok_or_else(|| io::Error::other("Paste chord unavailable in the active X11 layout"))
}

fn paste_modifiers_safe(effective: u16, held_or_latched: u16, locks: u16) -> bool {
    held_or_latched == 0 && effective & !locks == 0
}

pub(super) struct Layout {
    pub(super) group: u8,
    effective_modifiers: u16,
    held_or_latched: u16,
    first: u8,
    keys: Vec<xkb::KeySymMap>,
    types: Vec<xkb::KeyType>,
    modifiers: Vec<xkb::KeyModMap>,
}

impl Layout {
    pub(super) fn read(conn: &RustConnection) -> io::Result<Self> {
        let parts = xkb::MapPart::KEY_SYMS | xkb::MapPart::KEY_TYPES | xkb::MapPart::MODIFIER_MAP;
        let map = conn
            .xkb_get_map(
                DEVICE,
                parts,
                0u8.into(),
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0u8.into(),
                0,
                0,
                0,
                0,
                0,
                0,
            )
            .map_err(io::Error::other)?
            .reply()
            .map_err(io::Error::other)?;
        let state = conn
            .xkb_get_state(DEVICE)
            .map_err(io::Error::other)?
            .reply()
            .map_err(io::Error::other)?;
        Ok(Self {
            group: state.group.into(),
            effective_modifiers: state.mods.into(),
            held_or_latched: u16::from(state.base_mods) | u16::from(state.latched_mods),
            first: map.first_key_sym,
            keys: map
                .map
                .syms_rtrn
                .ok_or_else(|| io::Error::other("XKB key symbols unavailable"))?,
            types: map
                .map
                .types_rtrn
                .ok_or_else(|| io::Error::other("XKB key types unavailable"))?,
            modifiers: map
                .map
                .modmap_rtrn
                .ok_or_else(|| io::Error::other("XKB modifiers unavailable"))?,
        })
    }

    fn symbol(&self, key: &xkb::KeySymMap, mods: u16) -> Option<u32> {
        let count = key.group_info & 0xf;
        if count == 0 || count > 4 {
            return None;
        }
        let group = if self.group < count {
            self.group
        } else {
            // XKB specifies per-key wrap, clamp, or redirect for groups absent from this key.
            match key.group_info & 0xc0 {
                0 => self.group % count,
                0x40 => count - 1,
                0x80 => {
                    let g = (key.group_info >> 4) & 3;
                    if g < count { g } else { 0 }
                }
                _ => return None,
            }
        } as usize;
        let ty = self.types.get(usize::from(key.kt_index[group]))?;
        let mask = mods & u16::from(ty.mods_mask);
        let level = ty
            .map
            .iter()
            .find(|entry| entry.active && u16::from(entry.mods_mask) == mask)
            .map_or(0, |entry| entry.level);
        if level >= key.width {
            return None;
        }
        key.syms
            .get(group * usize::from(key.width) + usize::from(level))
            .copied()
    }

    fn modifier(&self, symbols: &[u32]) -> u16 {
        self.modifiers
            .iter()
            .filter_map(|m| {
                let key = self
                    .keys
                    .get(usize::from(m.keycode.checked_sub(self.first)?))?;
                symbols
                    .contains(&self.symbol(key, 0)?)
                    .then(|| u16::from(m.mods))
            })
            .fold(0, |mask, next| mask | next)
    }

    pub(super) fn grabs(&self, chord: Chord, roots: &[u32]) -> io::Result<BTreeSet<Grab>> {
        let symbol = match chord.key {
            0x08 => 0xff08,
            0x20 => 0x20,
            0x21 => 0xff55,
            0x22 => 0xff56,
            0x23 => 0xff57,
            0x24 => 0xff50,
            0x25..=0x28 => 0xff51 + u32::from(chord.key - 0x25),
            0x2d => 0xff63,
            0x2e => 0xffff,
            0x70..=0x87 => 0xffbe + u32::from(chord.key - 0x70),
            other => u32::from(other),
        };
        let locks = self.modifier(LOCK_KEYS);
        let mut mask = 0;
        for (flag, symbols) in [
            (1, &[0xffe9, 0xffea]),
            (2, &[0xffe3, 0xffe4]),
            (4, &[0xffe1, 0xffe2]),
            (8, &[0xffeb, 0xffec]),
        ] {
            if chord.modifiers & flag != 0 {
                let bit = self.modifier(symbols);
                if bit.count_ones() != 1 || bit & (mask | locks) != 0 {
                    return Err(io::Error::other(
                        "Missing or ambiguous modifiers in the active keyboard layout",
                    ));
                }
                mask |= bit;
            }
        }
        let mut result = BTreeSet::new();
        let mut variant = locks;
        loop {
            let mods = mask | variant;
            for (index, key) in self.keys.iter().enumerate() {
                if let Some(sym) = self.symbol(key, mods) {
                    let canonical = if (0x61..=0x7a).contains(&sym) {
                        sym - 0x20
                    } else {
                        sym
                    };
                    if canonical == symbol {
                        let code = self
                            .first
                            .checked_add(u8::try_from(index).map_err(io::Error::other)?)
                            .ok_or_else(|| io::Error::other("Invalid XKB keycode"))?;
                        result.extend(roots.iter().map(|&root| Grab { root, code, mods }));
                    }
                }
            }
            if variant == 0 {
                break;
            }
            variant = (variant - 1) & locks;
        }
        if !result.iter().any(|g| g.mods == mask) {
            return Err(io::Error::other(format!(
                "{chord} is not available in this keyboard layout"
            )));
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_allows_lock_state_but_not_held_or_latched_modifiers() {
        let locks = 0b0001_0010;
        assert!(paste_modifiers_safe(locks, 0, locks));
        assert!(!paste_modifiers_safe(0b0000_0001, 0, locks));
        assert!(!paste_modifiers_safe(locks, 0b0000_0010, locks));
    }

    #[test]
    fn letter_grabs_follow_the_effective_group_and_lock_variants() {
        let key = |groups: u8, syms: &[u32]| xkb::KeySymMap {
            group_info: groups,
            width: 1,
            syms: syms.to_vec(),
            ..Default::default()
        };
        let mut layout = Layout {
            group: 0,
            effective_modifiers: 0,
            held_or_latched: 0,
            first: 10,
            keys: vec![
                key(2, &[0x76, 0x6b]),
                key(2, &[0x6b, 0x76]),
                key(1, &[0xffe9]),
                key(1, &[0xffe1]),
                key(1, &[0xffe5]),
            ],
            types: vec![xkb::KeyType::default()],
            modifiers: vec![
                xkb::KeyModMap {
                    keycode: 12,
                    mods: 8u8.into(),
                },
                xkb::KeyModMap {
                    keycode: 13,
                    mods: 1u8.into(),
                },
                xkb::KeyModMap {
                    keycode: 14,
                    mods: 2u8.into(),
                },
            ],
        };
        let chord = "Alt+Shift+V".parse().unwrap();
        assert_eq!(
            layout.grabs(chord, &[1]).unwrap(),
            [
                Grab {
                    root: 1,
                    code: 10,
                    mods: 9
                },
                Grab {
                    root: 1,
                    code: 10,
                    mods: 11
                }
            ]
            .into()
        );
        layout.group = 1;
        assert_eq!(
            layout.grabs(chord, &[1]).unwrap(),
            [
                Grab {
                    root: 1,
                    code: 11,
                    mods: 9
                },
                Grab {
                    root: 1,
                    code: 11,
                    mods: 11
                }
            ]
            .into()
        );
    }
}
