//! Aturan konfirmasi kill switch: ketik tepat "KILL" (spasi tepi diabaikan) dan centang kotak.

pub fn confirmed(typed: &str, checked: bool) -> bool {
    checked && typed.trim() == "KILL"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_exact_word_and_checkbox() {
        assert!(confirmed("KILL", true));
        assert!(confirmed("  KILL ", true));
        assert!(!confirmed("KILL", false));
        assert!(!confirmed("kill", true));
        assert!(!confirmed("KILLS", true));
        assert!(!confirmed("", true));
    }
}
