//! Explains captured requests in plain words: transfers, approvals, permits.

use num_bigint::BigUint;
use serde::Serialize;
use serde_json::Value;
use sha3::{Digest, Keccak256};

use crate::{
    policy::is_read,
    wallet::{evm_checksum, tron_address},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    Read,
    Sign,
    Danger,
}

#[derive(Debug, Serialize)]
pub struct Field {
    pub name: String,
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The note is a warning, not a name.
    pub alarm: bool,
}

#[derive(Debug, Serialize)]
pub struct Decoded {
    pub title: String,
    pub risk: Risk,
    pub fields: Vec<Field>,
}

impl Decoded {
    fn new(title: impl Into<String>, risk: Risk) -> Self {
        Self {
            title: title.into(),
            risk,
            fields: Vec::new(),
        }
    }

    fn add(&mut self, name: &str, value: impl Into<String>) {
        self.note(name, value, None);
    }

    fn note(&mut self, name: &str, value: impl Into<String>, note: Option<String>) {
        let alarm = note.as_deref() == Some(UNLIMITED);
        self.fields.push(Field {
            name: name.into(),
            value: value.into(),
            note,
            alarm,
        });
    }

    fn address(&mut self, name: &str, address: String) {
        let note = known_contract(&address).map(str::to_owned);
        self.note(name, address, note);
    }
}

/// `(signature, argument names)`; names match the 32-byte words of the call, `-` hides a word.
const CALLS: &[(&str, &str)] = &[
    ("approve(address,uint256)", "spender amount"),
    ("increaseAllowance(address,uint256)", "spender amount"),
    ("increaseApproval(address,uint256)", "spender amount"),
    ("setApprovalForAll(address,bool)", "operator approved"),
    ("transfer(address,uint256)", "recipient amount"),
    (
        "transferFrom(address,address,uint256)",
        "from recipient amount",
    ),
    (
        "safeTransferFrom(address,address,uint256)",
        "from recipient token_id",
    ),
    ("transferOwnership(address)", "new_owner"),
    (
        "permit(address,address,uint256,uint256,uint8,bytes32,bytes32)",
        "owner spender amount deadline - - -",
    ),
    (
        "approve(address,address,uint160,uint48)",
        "token spender amount expiration",
    ),
    (
        "permit(address,((address,uint160,uint48,uint48),address,uint256),bytes)",
        "owner token amount expiration nonce spender deadline",
    ),
    (
        "permit(address,((address,uint160,uint48,uint48)[],address,uint256),bytes)",
        "owner",
    ),
    (
        "permitTransferFrom(((address,uint256),uint256,uint256),(address,uint256),address,bytes)",
        "token amount nonce deadline recipient requested_amount owner",
    ),
    ("multicall(bytes[])", ""),
    ("multicall(uint256,bytes[])", ""),
    ("execute(bytes,bytes[],uint256)", ""),
    ("claim()", ""),
    ("claimRewards()", ""),
    ("deposit()", ""),
    ("withdraw(uint256)", "amount"),
];
const DANGEROUS_CALLS: &[&str] = &[
    "approve",
    "increaseAllowance",
    "increaseApproval",
    "setApprovalForAll",
    "permit",
    "permitTransferFrom",
    "transferOwnership",
];
const ADDRESS_ARGS: &[&str] = &[
    "spender",
    "operator",
    "recipient",
    "from",
    "owner",
    "new_owner",
    "token",
];
const UNLIMITED: &str = "unlimited amount";
const MAX_FIELDS: usize = 60;

fn known_contract(address: &str) -> Option<&'static str> {
    Some(match address {
        "0xdAC17F958D2ee523a2206206994597C13D831ec7" => "USDT (Ethereum)",
        "0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48" => "USDC (Ethereum)",
        "0x6B175474E89094C44Da98b954EedeAC495271d0F" => "DAI (Ethereum)",
        "0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2" => "WETH (Ethereum)",
        "0x55d398326f99059fF775485246999027B3197955" => "USDT (BSC)",
        "0x000000000022D473030F116dDEE9F6B43aC78BA3" => "Permit2 (Uniswap)",
        "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t" => "USDT (TRON)",
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Style {
    Evm,
    Tron,
}

impl Style {
    fn address(self, bytes: &[u8; 20]) -> String {
        match self {
            Self::Evm => evm_checksum(bytes),
            Self::Tron => tron_address(bytes),
        }
    }
}

pub fn request(chain: &str, method: &str, params: &Value) -> Decoded {
    let first = |value: &Value| value.get(0).cloned().unwrap_or_else(|| value.clone());
    match method {
        _ if is_read(method) => Decoded::new("Data read", Risk::Read),
        "eth_sendTransaction" | "eth_signTransaction" => evm_transaction(chain, &first(params)),
        "wallet_sendCalls" => batch(chain, &first(params)),
        "eth_sign" | "personal_sign" | "tron_signMessage" | "solana_signMessage" => message(params),
        _ if method.starts_with("eth_signTypedData") => typed_data(params),
        "tron_signTransaction" => tron_transaction(params),
        _ => Decoded::new(format!("Signature request: {method}"), Risk::Sign),
    }
}

fn evm_transaction(chain: &str, tx: &Value) -> Decoded {
    let text = |name: &str| tx[name].as_str().unwrap_or_default();
    let data = if text("data").len() > 2 {
        text("data")
    } else {
        text("input")
    };
    let mut decoded = if data.len() > 2 {
        call(data, Style::Evm)
    } else {
        Decoded::new("Native coin transfer", Risk::Danger)
    };
    let arguments = std::mem::take(&mut decoded.fields);
    if !text("from").is_empty() {
        decoded.address("From", evm_address(text("from")));
    }
    let target = if data.len() > 2 {
        "Contract"
    } else {
        "Recipient"
    };
    match text("to") {
        "" => decoded.title = "Contract creation".into(),
        to => decoded.address(target, evm_address(to)),
    }
    if let Some(value) = quantity(&tx["value"]) {
        decoded.add(
            "Value",
            format!(
                "{} {} ({value} wei)",
                units(&value, 18),
                native_symbol(chain)
            ),
        );
    }
    if let Some(list) = tx["authorizationList"].as_array() {
        decoded.risk = Risk::Danger;
        for entry in list {
            let delegate = entry["address"].as_str().unwrap_or("?");
            decoded.add("EIP-7702: account delegated to", evm_address(delegate));
        }
    }
    decoded.fields.extend(arguments);
    decoded
}

fn batch(chain: &str, bundle: &Value) -> Decoded {
    let calls = bundle["calls"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut decoded = Decoded::new(format!("Batch of {} calls", calls.len()), Risk::Danger);
    for (index, tx) in calls.iter().enumerate() {
        let inner = evm_transaction(chain, tx);
        decoded.add(&format!("Call {}", index + 1), inner.title);
        decoded.fields.extend(inner.fields);
    }
    decoded.fields.truncate(MAX_FIELDS);
    decoded
}

fn call(data: &str, style: Style) -> Decoded {
    let Ok(bytes) = hex::decode(data.trim_start_matches("0x")) else {
        return Decoded::new("Contract call (malformed data)", Risk::Danger);
    };
    let (selector, body) = bytes.split_at(bytes.len().min(4));
    let (words, _) = body.as_chunks::<32>();
    let known = CALLS
        .iter()
        .find(|(signature, _)| Keccak256::digest(signature)[..4] == *selector);
    let Some((signature, names)) = known else {
        let mut decoded = Decoded::new("Call of an unknown contract function", Risk::Danger);
        decoded.add("Selector", format!("0x{}", hex::encode(selector)));
        for (index, word) in words.iter().enumerate().take(MAX_FIELDS) {
            let (value, note) = describe_word(word, style);
            decoded.note(&format!("Word {index}"), value, note);
        }
        return decoded;
    };
    let name = signature.split('(').next().unwrap_or_default();
    let risk = if DANGEROUS_CALLS.contains(&name) {
        Risk::Danger
    } else {
        Risk::Sign
    };
    let title = match name {
        "approve" | "increaseAllowance" | "increaseApproval" => "Token approval",
        "setApprovalForAll" => "Access to a whole NFT collection",
        "permit" | "permitTransferFrom" => "Permit: token approval by signature",
        "transfer" | "transferFrom" | "safeTransferFrom" => "Token transfer",
        "transferOwnership" => "Contract ownership transfer",
        _ => "Contract call",
    };
    let mut decoded = Decoded::new(title, risk);
    decoded.add("Function", *signature);
    for (name, word) in names
        .split(' ')
        .zip(words)
        .filter(|(name, _)| !matches!(*name, "" | "-"))
    {
        if ADDRESS_ARGS.contains(&name) {
            decoded.address(name, style.address(&low_bytes(word)));
        } else {
            let value = BigUint::from_bytes_be(word);
            decoded.note(name, value.to_string(), limit_note(&value));
        }
    }
    decoded
}

fn low_bytes(word: &[u8; 32]) -> [u8; 20] {
    word[12..].try_into().expect("32 - 12 = 20")
}

/// Best guess for a word of an unknown call: an address has 12 zero bytes and a long tail.
fn describe_word(word: &[u8; 32], style: Style) -> (String, Option<String>) {
    let raw = format!("0x{}", hex::encode(word));
    let value = BigUint::from_bytes_be(word);
    if let Some(note) = limit_note(&value) {
        return (raw, Some(note));
    }
    let note = if word[..12] == [0; 12] && value.bits() > 120 {
        format!("looks like address {}", style.address(&low_bytes(word)))
    } else if value.bits() <= 120 {
        format!("number {value}")
    } else {
        return (raw, None);
    };
    (raw, Some(note))
}

fn limit_note(value: &BigUint) -> Option<String> {
    let max = |bits: u32| (BigUint::from(1u8) << bits) - 1u8;
    (*value == max(256) || *value == max(160)).then(|| UNLIMITED.to_owned())
}

fn message(params: &Value) -> Decoded {
    let mut decoded = Decoded::new("Message signature", Risk::Sign);
    let parts = match params {
        Value::Array(items) => items.iter().collect(),
        Value::Object(map) => map.values().collect(),
        other => vec![other],
    };
    for text in parts.into_iter().filter_map(Value::as_str) {
        let is_address = text.len() == 42 && text.starts_with("0x");
        let plain = text.strip_prefix("0x").and_then(|digits| {
            String::from_utf8(hex::decode(digits).ok()?)
                .ok()
                .filter(|plain| !plain.is_empty())
        });
        match plain {
            Some(plain) if !is_address => decoded.add("Text", plain),
            _ => decoded.add(if is_address { "Address" } else { "Data" }, text),
        }
    }
    decoded
}

fn typed_data(params: &Value) -> Decoded {
    let parse = |item: &Value| match item {
        Value::String(text) => serde_json::from_str(text).ok().filter(Value::is_object),
        Value::Object(_) => Some(item.clone()),
        _ => None,
    };
    let items = params.as_array().map(Vec::as_slice).unwrap_or_default();
    let Some(data) = items.iter().find_map(parse) else {
        return Decoded::new("Typed data signature", Risk::Sign);
    };
    let kind = data["primaryType"].as_str().unwrap_or("?");
    let spends =
        kind.contains("Permit") || kind.contains("Order") || kind.contains("Authorization");
    let mut decoded = if spends {
        Decoded::new(
            format!("{kind} signature: gives access to tokens"),
            Risk::Danger,
        )
    } else {
        Decoded::new(format!("{kind} data signature"), Risk::Sign)
    };
    flatten("domain", &data["domain"], &mut decoded);
    flatten("", &data["message"], &mut decoded);
    decoded
}

fn flatten(path: &str, value: &Value, decoded: &mut Decoded) {
    let child = |key: &str| {
        if path.is_empty() {
            key.to_owned()
        } else {
            format!("{path}.{key}")
        }
    };
    if decoded.fields.len() >= MAX_FIELDS {
        return;
    }
    match value {
        Value::Null => {}
        Value::Object(map) => {
            map.iter()
                .for_each(|(key, value)| flatten(&child(key), value, decoded));
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                flatten(&child(&index.to_string()), item, decoded);
            }
        }
        Value::String(text) if text.len() == 42 && text.starts_with("0x") => {
            decoded.address(path, evm_address(text));
        }
        other => {
            let text = other
                .as_str()
                .map_or_else(|| other.to_string(), str::to_owned);
            let note = quantity(other).as_ref().and_then(limit_note);
            decoded.note(path, text, note);
        }
    }
}

fn tron_transaction(params: &Value) -> Decoded {
    let Some(tx) = find_object(params, "raw_data") else {
        return Decoded::new("TRON transaction signature", Risk::Danger);
    };
    let raw = &tx["raw_data"];
    let contract = &raw["contract"][0];
    let value = &contract["parameter"]["value"];
    let kind = contract["type"].as_str().unwrap_or("?");
    let data = value["data"].as_str().unwrap_or_default();
    let mut decoded = match kind {
        "TriggerSmartContract" => call(data, Style::Tron),
        "TransferContract" => Decoded::new("TRX transfer", Risk::Danger),
        "AccountPermissionUpdateContract" => {
            Decoded::new("TRON account owner change", Risk::Danger)
        }
        _ => Decoded::new(format!("TRON transaction {kind}"), Risk::Danger),
    };
    let arguments = std::mem::take(&mut decoded.fields);
    for (key, name) in [
        ("owner_address", "From"),
        ("contract_address", "Contract"),
        ("to_address", "Recipient"),
    ] {
        if let Some(address) = value[key].as_str() {
            decoded.address(name, tron_from_hex(address));
        }
    }
    for (amount, name) in [
        (&value["amount"], "Value"),
        (&value["call_value"], "Value"),
        (&raw["fee_limit"], "fee_limit"),
    ] {
        if let Some(sun) = quantity(amount) {
            decoded.add(name, format!("{} TRX ({sun} sun)", units(&sun, 6)));
        }
    }
    if kind == "AccountPermissionUpdateContract" {
        flatten("permissions", value, &mut decoded);
    }
    decoded.fields.extend(arguments);
    // The wallet signs raw_data_hex, so a different readable part is a trick.
    if let Some(raw_hex) = tx["raw_data_hex"].as_str()
        && !raw_hex.to_lowercase().contains(&data.to_lowercase())
    {
        decoded.add(
            "Warning",
            "raw_data_hex does not match the readable part of the transaction",
        );
    }
    decoded
}

pub fn find_object<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) if map.contains_key(key) => Some(value),
        Value::Object(map) => map.values().find_map(|item| find_object(item, key)),
        Value::Array(items) => items.iter().find_map(|item| find_object(item, key)),
        _ => None,
    }
}

fn tron_from_hex(address: &str) -> String {
    let bytes = hex::decode(address)
        .ok()
        .filter(|bytes| bytes.first() == Some(&0x41));
    let bytes = bytes.and_then(|bytes| <[u8; 20]>::try_from(&bytes[1..]).ok());
    bytes.map_or_else(|| address.to_owned(), |bytes| tron_address(&bytes))
}

fn evm_address(address: &str) -> String {
    let mut bytes = [0u8; 20];
    match hex::decode_to_slice(address.trim_start_matches("0x"), &mut bytes) {
        Ok(()) => evm_checksum(&bytes),
        Err(_) => address.to_owned(),
    }
}

/// Reads a JSON number, a decimal string or a 0x-quantity.
fn quantity(value: &Value) -> Option<BigUint> {
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    match text.strip_prefix("0x") {
        Some("") => None,
        Some(digits) => BigUint::parse_bytes(digits.as_bytes(), 16),
        None => BigUint::parse_bytes(text.as_bytes(), 10),
    }
}

fn units(value: &BigUint, decimals: usize) -> String {
    let digits = format!("{:0>width$}", value.to_string(), width = decimals + 1);
    let (whole, fraction) = digits.split_at(digits.len() - decimals);
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        whole.to_owned()
    } else {
        format!("{whole}.{fraction}")
    }
}

/// Formats a 0x-quantity returned by a node.
pub fn format_units(hex_quantity: &str, decimals: usize) -> String {
    let value = quantity(&Value::from(hex_quantity)).unwrap_or_default();
    units(&value, decimals)
}

fn native_symbol(chain: &str) -> &'static str {
    match chain {
        "eip155:56" => "BNB",
        "eip155:100" => "xDAI",
        "eip155:137" => "POL",
        "eip155:146" => "S",
        "eip155:5000" => "MNT",
        "eip155:42220" => "CELO",
        "eip155:43114" => "AVAX",
        "eip155:1" | "eip155:10" | "eip155:324" | "eip155:8453" | "eip155:42161"
        | "eip155:59144" | "eip155:534352" => "ETH",
        _ => "native coins",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SPENDER: &str = "0x1111111254EEB25477B68fb85Ed929f73A960582";

    fn field<'a>(decoded: &'a Decoded, name: &str) -> &'a Field {
        decoded
            .fields
            .iter()
            .find(|field| field.name == name)
            .unwrap_or_else(|| panic!("{name}"))
    }

    fn approve_data() -> String {
        format!(
            "095ea7b3{:0>64}{}",
            &SPENDER[2..].to_lowercase(),
            "f".repeat(64)
        )
    }

    #[test]
    fn native_drain() {
        let params =
            json!([{"to": SPENDER.to_lowercase(), "data": "0x", "value": "0x14d1120d7b160000"}]);
        let decoded = request("eip155:1", "eth_sendTransaction", &params);
        assert_eq!(decoded.risk, Risk::Danger);
        assert_eq!(field(&decoded, "Recipient").value, SPENDER);
        assert_eq!(
            field(&decoded, "Value").value,
            "1.5 ETH (1500000000000000000 wei)"
        );
    }

    #[test]
    fn unlimited_approve() {
        let token = "0xdac17f958d2ee523a2206206994597c13d831ec7";
        let params = json!([{"to": token, "data": format!("0x{}", approve_data())}]);
        let decoded = request("eip155:1", "eth_sendTransaction", &params);
        assert_eq!(decoded.risk, Risk::Danger);
        assert_eq!(field(&decoded, "spender").value, SPENDER);
        assert_eq!(
            field(&decoded, "amount").note.as_deref(),
            Some("unlimited amount")
        );
        assert_eq!(
            field(&decoded, "Contract").note.as_deref(),
            Some("USDT (Ethereum)")
        );
    }

    #[test]
    fn permit2_typed_data_as_string() {
        let data = json!({
            "primaryType": "PermitSingle", "domain": {"name": "Permit2", "chainId": 1},
            "message": {"details": {"amount": "1461501637330902918203684832716283019655932542975"},
                        "spender": SPENDER},
        });
        let params = json!([SPENDER, data.to_string()]);
        let decoded = request("eip155:1", "eth_signTypedData_v4", &params);
        assert_eq!(decoded.risk, Risk::Danger);
        assert_eq!(field(&decoded, "spender").value, SPENDER);
        assert!(field(&decoded, "details.amount").note.is_some());
    }

    #[test]
    fn tron_approve_and_spoofed_hex() {
        let transaction = |raw_hex: String| {
            json!({"address": "T", "transaction": {"transaction": {"raw_data_hex": raw_hex, "raw_data": {
                "fee_limit": 100000000, "contract": [{"type": "TriggerSmartContract", "parameter": {"value": {
                    "data": approve_data(),
                    "contract_address": "41a614f803b6fd780986a42c78ec9c7f77e6ded13c"}}}]}}}})
        };
        let honest = transaction(format!("0a02{}", approve_data()));
        let decoded = request("tron:0x2b6653dc", "tron_signTransaction", &honest);
        assert_eq!(
            field(&decoded, "Contract").note.as_deref(),
            Some("USDT (TRON)")
        );
        assert!(field(&decoded, "spender").value.starts_with('T'));
        assert_eq!(
            field(&decoded, "fee_limit").value,
            "100 TRX (100000000 sun)"
        );
        assert!(decoded.fields.iter().all(|field| field.name != "Warning"));

        let spoofed = request(
            "tron:0x2b6653dc",
            "tron_signTransaction",
            &transaction("0a02".into()),
        );
        field(&spoofed, "Warning");
    }

    #[test]
    fn hostile_input_does_not_panic() {
        for params in [
            json!(null),
            json!([]),
            json!([{"to": "0x", "data": "0xzz", "value": "0x"}]),
            json!([{"data": "0x01"}]),
            json!({"raw_data": 5}),
            json!(["0x", "{}"]),
        ] {
            for method in [
                "eth_sendTransaction",
                "wallet_sendCalls",
                "personal_sign",
                "eth_signTypedData_v4",
                "tron_signTransaction",
                "x",
            ] {
                request("eip155:1", method, &params);
            }
        }
    }

    #[test]
    fn selectors_of_known_calls() {
        let selector = |signature: &str| hex::encode(&Keccak256::digest(signature)[..4]);
        assert_eq!(selector(CALLS[0].0), "095ea7b3");
        assert!(
            CALLS
                .iter()
                .any(|(signature, _)| selector(signature) == "2b67b570")
        );
        assert!(
            CALLS
                .iter()
                .any(|(signature, _)| selector(signature) == "30f28b7a")
        );
    }
}
