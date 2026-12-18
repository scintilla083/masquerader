//! What the simulated wallet answers. Reads are served; everything else is rejected or gets
//! a fake signature of zeros. There are no keys in this program, so it cannot really sign.

use std::{collections::BTreeMap, time::Duration};

use anyhow::{Context, Result};
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    decode::find_object,
    wallet::{Family, Wallet, tron_bytes},
};

const PUBLIC_RPC: &[(&str, &str)] = &[
    ("1", "https://ethereum-rpc.publicnode.com"),
    ("10", "https://optimism-rpc.publicnode.com"),
    ("56", "https://bsc-rpc.publicnode.com"),
    ("100", "https://gnosis-rpc.publicnode.com"),
    ("137", "https://polygon-bor-rpc.publicnode.com"),
    ("146", "https://sonic-rpc.publicnode.com"),
    ("324", "https://mainnet.era.zksync.io"),
    ("5000", "https://mantle-rpc.publicnode.com"),
    ("8453", "https://base-rpc.publicnode.com"),
    ("42161", "https://arbitrum-one-rpc.publicnode.com"),
    ("42220", "https://celo-rpc.publicnode.com"),
    ("43114", "https://avalanche-c-chain-rpc.publicnode.com"),
    ("59144", "https://linea-rpc.publicnode.com"),
    ("534352", "https://scroll-rpc.publicnode.com"),
];
const TRON_RPC: &str = "https://api.trongrid.io/jsonrpc";

/// Methods that only read the chain and are safe to forward to a public node.
const FORWARDED: &[&str] = &[
    "eth_blockNumber",
    "eth_call",
    "eth_createAccessList",
    "eth_estimateGas",
    "eth_feeHistory",
    "eth_gasPrice",
    "eth_getBalance",
    "eth_getBlockByHash",
    "eth_getBlockByNumber",
    "eth_getCode",
    "eth_getLogs",
    "eth_getStorageAt",
    "eth_getTransactionByHash",
    "eth_getTransactionCount",
    "eth_getTransactionReceipt",
    "eth_maxPriorityFeePerGas",
];

/// Wallet methods answered locally without a signature.
const LOCAL: &[&str] = &[
    "eth_accounts",
    "eth_chainId",
    "eth_requestAccounts",
    "net_version",
    "wallet_addEthereumChain",
    "wallet_getCallsStatus",
    "wallet_getCapabilities",
    "wallet_getPermissions",
    "wallet_requestPermissions",
    "wallet_switchEthereumChain",
    "wallet_watchAsset",
    "web3_clientVersion",
];

pub fn is_read(method: &str) -> bool {
    FORWARDED.contains(&method) || LOCAL.contains(&method)
}

/// What to do with requests that need a key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Hold the request until the user decides.
    #[default]
    Ask,
    Reject,
    Fake,
}

/// A well-formed but invalid answer made of zeros, to see what the dapp does after "signing".
/// Returns None for methods whose answer format is unknown.
pub fn fake_signature(method: &str, params: &Value) -> Option<Value> {
    let zeros = |bytes: usize| format!("0x{}", "00".repeat(bytes));
    let solana = || bs58::encode([0u8; 64]).into_string();
    Some(match method {
        "eth_sendTransaction" | "eth_sendRawTransaction" => json!(zeros(32)),
        "personal_sign" | "eth_sign" | "eth_signTransaction" => json!(zeros(65)),
        _ if method.starts_with("eth_signTypedData") => json!(zeros(65)),
        "wallet_sendCalls" => json!({"id": zeros(32)}),
        "tron_signMessage" => json!({"signature": zeros(65)}),
        "tron_signTransaction" => {
            let mut transaction = find_object(params, "raw_data")?.clone();
            transaction["signature"] = json!(["00".repeat(65)]);
            transaction
        }
        "solana_signMessage" | "solana_signTransaction" | "solana_signAndSendTransaction" => {
            json!({"signature": solana()})
        }
        "solana_signAllTransactions" => json!({"transactions": params["transactions"]}),
        _ => return None,
    })
}

/// JSON-RPC `error` object used for everything that would need a key.
pub fn rejection() -> Value {
    json!({"code": 4001, "message": "User rejected the request."})
}

#[derive(Clone)]
pub struct Responder {
    http: reqwest::Client,
    overrides: BTreeMap<String, String>,
}

impl Responder {
    pub fn new(overrides: BTreeMap<String, String>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .build()
            .expect("static HTTP client settings are valid");
        Self { http, overrides }
    }

    /// Returns the `result` or the `error` for a dapp request on a CAIP-2 chain.
    pub async fn answer(
        &self,
        chain: &str,
        method: &str,
        params: &Value,
        wallets: &[Wallet],
    ) -> Result<Value, Value> {
        let reference = chain.strip_prefix("eip155:").unwrap_or(chain);
        if FORWARDED.contains(&method) {
            return self.forward(reference, method, params).await;
        }
        if !LOCAL.contains(&method) {
            return Err(rejection());
        }
        Ok(match method {
            "eth_chainId" => json!(format!("{:#x}", reference.parse::<u64>().unwrap_or(1))),
            "net_version" => json!(reference),
            "eth_accounts" | "eth_requestAccounts" => wallets
                .iter()
                .filter(|wallet| wallet.family == Family::Evm)
                .map(|wallet| json!(wallet.address))
                .collect(),
            "wallet_getPermissions" | "wallet_requestPermissions" => {
                json!([{"parentCapability": "eth_accounts"}])
            }
            "wallet_getCapabilities" => json!({}),
            "wallet_getCallsStatus" => json!({
                "version": "2.0.0", "id": params[0], "chainId": format!("{:#x}", reference.parse::<u64>().unwrap_or(1)),
                "status": 100, "atomic": true,
            }),
            "wallet_watchAsset" => json!(true),
            "web3_clientVersion" => json!("MetaMask/v12"),
            _ => Value::Null,
        })
    }

    fn node(&self, chain: &str) -> Option<&str> {
        let public = || {
            PUBLIC_RPC
                .iter()
                .find(|(id, _)| *id == chain)
                .map(|(_, url)| *url)
        };
        self.overrides
            .get(chain)
            .map(String::as_str)
            .or_else(public)
    }

    async fn forward(&self, chain: &str, method: &str, params: &Value) -> Result<Value, Value> {
        let internal = |message: String| json!({"code": -32603, "message": message});
        let node = self
            .node(chain)
            .ok_or_else(|| internal(format!("no RPC for chain {chain}")))?;
        let mut answer = self
            .post(node, method, params)
            .await
            .map_err(|error| internal(error.to_string()))?;
        match answer.get_mut("error") {
            Some(error) => Err(error.take()),
            None => Ok(answer["result"].take()),
        }
    }

    async fn post(&self, node: &str, method: &str, params: &Value) -> Result<Value> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let response = self.http.post(node).json(&body).send().await;
        // The node URL may hold an API key, so it must not leak into errors sent to the dapp.
        let response = response.map_err(reqwest::Error::without_url)?;
        response
            .json()
            .await
            .map_err(reqwest::Error::without_url)
            .context("RPC returned no JSON")
    }

    /// Native and USDT balance in base units; drainers choose the attack by them.
    pub async fn balances(&self, wallet: &Wallet) -> Result<(String, String)> {
        let (node, usdt, owner) = match wallet.family {
            Family::Evm => (
                self.node("1").context("no RPC for Ethereum")?,
                "0xdac17f958d2ee523a2206206994597c13d831ec7",
                wallet.address.to_lowercase(),
            ),
            Family::Tron => (
                self.overrides.get("tron").map_or(TRON_RPC, String::as_str),
                "0xa614f803b6fd780986a42c78ec9c7f77e6ded13c",
                format!(
                    "0x{}",
                    hex::encode(tron_bytes(&wallet.address).context("invalid address")?)
                ),
            ),
            Family::Solana => anyhow::bail!("Solana balances are not supported"),
        };
        let data = format!("0x70a08231{:0>64}", &owner[2..]);
        let call = json!([{"to": usdt, "data": data}, "latest"]);
        let native_params = json!([owner, "latest"]);
        let (native, token) = tokio::try_join!(
            self.post(node, "eth_getBalance", &native_params),
            self.post(node, "eth_call", &call),
        )?;
        let quantity = |answer: Value| {
            answer["result"]
                .as_str()
                .map(str::to_owned)
                .context("the node returned no balance")
        };
        Ok((quantity(native)?, quantity(token)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn answer(method: &str) -> Result<Value, Value> {
        let wallet = Wallet {
            address: "0xabc".into(),
            family: Family::Evm,
            label: String::new(),
        };
        // Every node is unreachable, so a forwarded method would return -32603, not 4001.
        let nowhere = BTreeMap::from([("56".into(), "http://127.0.0.1:1".into())]);
        Responder::new(nowhere)
            .answer("eip155:56", method, &json!([]), &[wallet])
            .await
    }

    #[tokio::test]
    async fn rejects_everything_that_signs_or_is_unknown() {
        for method in [
            "eth_sendTransaction",
            "eth_sendRawTransaction",
            "eth_signTransaction",
            "eth_sign",
            "personal_sign",
            "eth_signTypedData_v4",
            "wallet_sendCalls",
            "tron_signTransaction",
            "solana_signAndSendTransaction",
            "some_future_method",
        ] {
            assert_eq!(answer(method).await.unwrap_err()["code"], 4001, "{method}");
            assert!(!is_read(method));
        }
    }

    #[test]
    fn fake_signatures_hold_no_data() {
        assert_eq!(
            fake_signature("eth_sendTransaction", &json!([])).unwrap(),
            format!("0x{}", "0".repeat(64))
        );
        assert_eq!(
            fake_signature("personal_sign", &json!([])).unwrap(),
            format!("0x{}", "0".repeat(130))
        );
        let params = json!({"transaction": {"transaction": {"raw_data": {}, "txID": "ab"}}});
        let signed = fake_signature("tron_signTransaction", &params).unwrap();
        assert_eq!(
            signed,
            json!({"raw_data": {}, "txID": "ab", "signature": ["0".repeat(130)]})
        );
        assert!(fake_signature("tron_signTransaction", &json!({})).is_none());
        assert!(fake_signature("some_future_method", &json!([])).is_none());
    }

    #[tokio::test]
    async fn answers_reads_for_the_requested_chain() {
        assert_eq!(answer("eth_chainId").await.unwrap(), "0x38");
        assert_eq!(answer("eth_accounts").await.unwrap(), json!(["0xabc"]));
        assert_eq!(answer("eth_getBalance").await.unwrap_err()["code"], -32603);
    }
}
