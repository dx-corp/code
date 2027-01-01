//! Private files read or copied since the app started, so the same contents
//! under another name are private too. Kept in memory only.

use std::path::Path;
use std::sync::{LazyLock, PoisonError, RwLock};

use sha2::{Digest, Sha256};

const MAX_BYTES: u64 = 1024 * 1024;
/// Shorter contents say nothing about where they came from.
const MIN_BYTES: u64 = 8;
const MAX_KNOWN: usize = 1024;

type Contents = (u64, [u8; 32]);

static KNOWN: LazyLock<RwLock<Vec<Contents>>> = LazyLock::new(RwLock::default);

pub(super) fn remember(file: &Path) {
    let Some(contents) = size(file).and_then(|size| contents(file, size)) else {
        return;
    };
    let mut known = KNOWN.write().unwrap_or_else(PoisonError::into_inner);
    if !known.contains(&contents) {
        if known.len() == MAX_KNOWN {
            known.remove(0);
        }
        known.push(contents);
    }
}

pub(super) fn is_known(file: &Path) -> bool {
    let known = KNOWN.read().unwrap_or_else(PoisonError::into_inner);
    if known.is_empty() {
        return false;
    }
    size(file)
        .filter(|size| known.iter().any(|(length, _)| length == size))
        .and_then(|size| contents(file, size))
        .is_some_and(|contents| known.contains(&contents))
}

fn size(file: &Path) -> Option<u64> {
    let file = std::fs::metadata(file).ok()?;
    (file.is_file() && (MIN_BYTES..=MAX_BYTES).contains(&file.len())).then_some(file.len())
}

fn contents(file: &Path, size: u64) -> Option<Contents> {
    Some((size, Sha256::digest(std::fs::read(file).ok()?).into()))
}
