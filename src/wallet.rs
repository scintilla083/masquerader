//! Public addresses the simulator can pretend to own. Private keys are never accepted.

use serde::{Deserialize, Serialize};
use sha3::{Digest, Keccak256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Evm,
    Tron,
    Solana,
}

impl Family {
    pub fn namespace(self) -> &'static str {
        match self {
            Self::Evm => "eip155",
            Self::Tron => "tron",
            Self::Solana => "solana",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Wallet {
    pub address: String,
    pub family: Family,
    #[serde(default)]
    pub label: String,
}

/// Result of pasting a list: one wallet per line, anything around the address is its label.
pub struct Parsed {
    pub wallets: Vec<Wallet>,
    pub skipped: usize,
}

pub fn parse_list(text: &str) -> Parsed {
    let mut parsed = Parsed {
        wallets: Vec::new(),
        skipped: 0,
    };
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let found = parse_line(line);
        parsed.skipped += usize::from(found.is_empty());
        parsed.wallets.extend(found);
    }
    parsed
}

fn parse_line(line: &str) -> Vec<Wallet> {
    let separator = |c: char| c.is_whitespace() || matches!(c, ',' | ';' | '|' | '"');
    let (mut wallets, mut words) = (Vec::new(), Vec::new());
    for token in line.split(separator).filter(|token| !token.is_empty()) {
        match recognize(token) {
            Some((family, address)) => wallets.push(Wallet {
                address,
                family,
                label: String::new(),
            }),
            None => words.push(token),
        }
    }
    if let [wallet] = wallets.as_mut_slice() {
        wallet.label = words.join(" ");
    }
    wallets
}

fn recognize(token: &str) -> Option<(Family, String)> {
    if let Some(digits) = token.strip_prefix("0x") {
        let bytes: [u8; 20] = hex::decode(digits).ok()?.try_into().ok()?;
        return Some((Family::Evm, evm_checksum(&bytes)));
    }
    if tron_bytes(token).is_some() {
        return Some((Family::Tron, token.to_owned()));
    }
    let is_solana = bs58::decode(token)
        .into_vec()
        .is_ok_and(|bytes| bytes.len() == 32);
    is_solana.then(|| (Family::Solana, token.to_owned()))
}

pub fn evm_checksum(bytes: &[u8; 20]) -> String {
    let lower = hex::encode(bytes);
    let hash = hex::encode(Keccak256::digest(&lower));
    let cased = lower.chars().zip(hash.chars()).map(|(c, h)| match h {
        '8'..='f' => c.to_ascii_uppercase(),
        _ => c,
    });
    format!("0x{}", cased.collect::<String>())
}

/// Decodes a base58check TRON address to its 20 significant bytes.
pub fn tron_bytes(address: &str) -> Option<[u8; 20]> {
    let bytes = bs58::decode(address)
        .with_check(Some(0x41))
        .into_vec()
        .ok()?;
    bytes.get(1..)?.try_into().ok()
}

pub fn tron_address(bytes: &[u8; 20]) -> String {
    bs58::encode([&[0x41], bytes.as_slice()].concat())
        .with_check()
        .into_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const USDT_ETH: &str = "0xdAC17F958D2ee523a2206206994597C13D831ec7";
    const USDT_TRON: &str = "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t";

    #[test]
    fn parses_mixed_list() {
        let text = format!(
            "{} ETH whale\n{USDT_TRON}\n\nSo11111111111111111111111111111111111111112, sol\njunk",
            USDT_ETH.to_lowercase()
        );
        let parsed = parse_list(&text);
        let addresses: Vec<_> = parsed
            .wallets
            .iter()
            .map(|w| (w.family, w.address.as_str()))
            .collect();
        assert_eq!(addresses[0], (Family::Evm, USDT_ETH));
        assert_eq!(addresses[1], (Family::Tron, USDT_TRON));
        assert_eq!(addresses[2].0, Family::Solana);
        assert_eq!(parsed.wallets[0].label, "ETH whale");
        assert_eq!(parsed.skipped, 1);
    }

    #[test]
    fn never_accepts_private_keys() {
        let evm_key = format!("0x{}", "ab".repeat(32));
        let solana_key = bs58::encode([7u8; 64]).into_string();
        assert!(
            parse_list(&format!("{evm_key}\n{}\n{solana_key}", "ab".repeat(32)))
                .wallets
                .is_empty()
        );
    }

    #[test]
    fn tron_round_trip() {
        assert_eq!(tron_address(&tron_bytes(USDT_TRON).unwrap()), USDT_TRON);
        assert!(tron_bytes("TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6x").is_none());
    }
}
