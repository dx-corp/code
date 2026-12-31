//! Scratch space for one native tool loop. Only the result of matching the
//! fixed credential patterns is reusable. Always check current known values.
//! Keep exact text so a hash collision cannot cause a missed credential.

use super::*;

#[derive(Default)]
pub(crate) struct PatternMisses {
    texts: HashSet<String>,
    bytes: usize,
}

impl PatternMisses {
    const MAX_BYTES: usize = 256 * 1024;
    const MAX_ENTRIES: usize = 2048;

    pub(super) fn contains(&self, input: &str) -> bool {
        input.len() <= Self::MAX_BYTES && self.texts.contains(input)
    }

    pub(super) fn remember(&mut self, input: &str) {
        if self.texts.len() < Self::MAX_ENTRIES && input.len() <= Self::MAX_BYTES - self.bytes {
            self.texts.insert(input.to_owned());
            self.bytes += input.len();
        }
    }
}

impl Drop for PatternMisses {
    fn drop(&mut self) {
        for mut text in self.texts.drain() {
            text.zeroize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_text_still_uses_current_credentials() {
        let vault = CredentialVault::new();
        let mut misses = PatternMisses::default();
        let raw = "fixture-value-1234567890";
        let line = format!("Use {raw}");
        for _ in 0..3 {
            assert_eq!(vault.vault_provider_text(&line, Some(&mut misses)), line);
            assert!(misses.contains(&line));
            assert_eq!(misses.bytes, line.len());
        }
        let changed = format!("token: {raw}");
        let masked = vault.vault_provider_text(&changed, Some(&mut misses));
        assert!(!masked.contains(raw));
        assert!(!misses.contains(&changed));
        let safe = vault.vault_provider_text(&line, Some(&mut misses));
        assert!(!safe.contains(raw));
        assert_eq!(safe, vault.vault_in_text(&line));
        assert_eq!(vault.vault_provider_text(&safe, Some(&mut misses)), safe);
        assert!(!misses.contains(&safe));
        vault.clear();
        assert_eq!(vault.vault_provider_text(&line, Some(&mut misses)), line);
        assert!(vault.attest_provider_text(&safe).is_err());
    }

    #[test]
    fn full_cache_falls_back_to_scanning() {
        let mut misses = PatternMisses::default();
        let vault = CredentialVault::new();
        let large = "a".repeat(PatternMisses::MAX_BYTES + 1);
        assert_eq!(vault.vault_provider_text(&large, Some(&mut misses)), large);
        assert_eq!(misses.bytes, 0);
        for i in 0..=PatternMisses::MAX_ENTRIES {
            let text = format!("module {i}");
            assert_eq!(vault.vault_provider_text(&text, Some(&mut misses)), text);
        }
        assert_eq!(misses.texts.len(), PatternMisses::MAX_ENTRIES);
        let secret = "token: fixture-value-1234567890";
        let masked = vault.vault_provider_text(secret, Some(&mut misses));
        assert!(masked.contains("{{CRED|"));
        assert_eq!(masked, vault.vault_in_text(secret));
    }
}
