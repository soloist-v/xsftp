/// Unix permission editing in the same shape as KDE Dolphin's simple view.
///
/// Directory classes use enter / view / modify. File classes use view / modify,
/// and the executable bit is kept separate so a mode like `0755` still shows as
/// "view and modify" plus executable.

pub fn class_bits(mode: u32, shift: u32) -> u8 {
    ((mode >> shift) & 7) as u8
}

pub fn sticky(mode: u32) -> bool {
    mode & 0o1000 != 0
}

pub fn executable(mode: u32) -> bool {
    mode & 0o111 != 0
}

pub fn file_choice(bits: u8) -> u8 {
    match bits & 6 {
        0 if bits & 1 == 0 => 0,
        4 => 4,
        6 => 6,
        _ => bits,
    }
}

pub fn compose_mode(old: u32, is_dir: bool, owner: u8, group: u8, other: u8, sticky_on: bool, executable_on: bool) -> u32 {
    let mut mode = old & !0o7777;
    mode |= old & 0o6000;
    if is_dir {
        if sticky_on {
            mode |= 0o1000;
        }
        mode |= ((owner as u32 & 7) << 6) | ((group as u32 & 7) << 3) | (other as u32 & 7);
        return mode;
    }
    mode |= old & 0o1000;
    mode | (u32::from(file_class(owner, executable_on)) << 6)
        | (u32::from(file_class(group, executable_on)) << 3)
        | u32::from(file_class(other, executable_on))
}

fn file_class(selected: u8, executable_on: bool) -> u8 {
    if matches!(selected, 0 | 4 | 6) {
        let mut bits = selected & 6;
        if bits != 0 && executable_on {
            bits |= 1;
        }
        return bits;
    }
    if executable_on {
        selected | 1
    } else {
        selected & !1
    }
}

pub fn symbolic(mode: u32, is_dir: bool) -> String {
    let kind = if is_dir { 'd' } else { '-' };
    format!(
        "{kind}{}{}{}",
        rwx(class_bits(mode, 6)),
        rwx(class_bits(mode, 3)),
        rwx(class_bits(mode, 0))
    )
}

pub fn rwx(bits: u8) -> String {
    let bit = |flag, yes| if bits & flag != 0 { yes } else { '-' };
    format!("{}{}{}", bit(4, 'r'), bit(2, 'w'), bit(1, 'x'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_round_trip_keeps_dolphin_presets() {
        let mode = 0o40755;
        assert_eq!(class_bits(mode, 6), 7);
        assert_eq!(class_bits(mode, 3), 5);
        assert_eq!(class_bits(mode, 0), 5);
        assert!(!sticky(mode));
        assert_eq!(compose_mode(mode, true, 7, 5, 5, false, false) & 0o7777, 0o755);
    }

    #[test]
    fn executable_file_stays_executable_when_modify_is_unchanged() {
        let mode = 0o100755;
        assert_eq!(file_choice(7), 6);
        assert!(executable(mode));
        assert_eq!(compose_mode(mode, false, 6, 4, 4, false, true) & 0o777, 0o755);
    }

    #[test]
    fn clearing_executable_removes_search_bits() {
        let mode = 0o100755;
        assert_eq!(compose_mode(mode, false, 6, 4, 4, false, false) & 0o777, 0o644);
    }
}
