use anyhow::Result;
use near_api::types::TxExecutionStatus;
use near_api::{
    Account, AccountId, Contract, NearGas, NearToken, NetworkConfig, RPCEndpoint, Signer, Tokens,
    signer,
};
use near_sandbox::{GenesisAccount, Sandbox};
use serde_json::json;
use std::sync::Arc;

const NFT_TUTORIAL_WASM: &[u8] = include_bytes!("../__tests__/ext-wasm/nft-tutorial.wasm");
/// Mainnet account whose linkdrop contract state must stay compatible with this code.
const MAINNET_LINKDROP_ACCOUNT: &str = "near";

/// Builds the contract from the current sources with `cargo near` once per test run.
fn linkdrop_wasm() -> &'static [u8] {
    static WASM: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    WASM.get_or_init(|| {
        let path = cargo_near_build::build_with_cli(Default::default())
            .expect("failed to build the linkdrop contract with cargo-near");
        std::fs::read(&path).expect("failed to read the built linkdrop contract")
    })
}

async fn setup_sandbox() -> Result<(
    Sandbox,
    NetworkConfig,
    AccountId,
    Arc<Signer>,
    AccountId,
    Arc<Signer>,
)> {
    // Start sandbox
    let sandbox = Sandbox::start_sandbox().await?;
    let network_config = NetworkConfig {
        network_name: "sandbox".to_string(),
        rpc_endpoints: vec![RPCEndpoint::new(sandbox.rpc_addr.parse()?)],
        ..NetworkConfig::testnet()
    };

    // Get genesis account
    let genesis_account = GenesisAccount::default();
    let root_id: AccountId = genesis_account.account_id.as_str().parse()?;
    let root_signer: Arc<Signer> = Signer::from_secret_key(genesis_account.private_key.parse()?)?;

    // Deploy linkdrop contract to root account with init call
    Contract::deploy(root_id.clone())
        .use_code(linkdrop_wasm().to_vec())
        .with_init_call("new", json!({}))?
        .with_signer(root_signer.clone())
        .send_to(&network_config)
        .await?
        .assert_success();

    // Create test account
    let creator_id: AccountId = format!("creator.{}", root_id).parse()?;
    let creator_key = signer::generate_secret_key()?;
    Account::create_account(creator_id.clone())
        .fund_myself(root_id.clone(), NearToken::from_near(50))
        .with_public_key(creator_key.public_key())
        .with_signer(root_signer.clone())
        .send_to(&network_config)
        .await?
        .assert_success();
    let creator_signer = Signer::from_secret_key(creator_key)?;

    Ok((
        sandbox,
        network_config,
        root_id,
        root_signer,
        creator_id,
        creator_signer,
    ))
}

async fn wait_blocks(network: &NetworkConfig, blocks: u64) -> Result<()> {
    let height = near_api::Chain::block_number().fetch_from(network).await?;
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while near_api::Chain::block_number().fetch_from(network).await? < height + blocks {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await?
}

fn generate_key_pairs(num_keys: usize) -> Result<Vec<String>> {
    let mut public_keys = Vec::new();

    for _ in 0..num_keys {
        let secret_key = signer::generate_secret_key()?;
        public_keys.push(secret_key.public_key().to_string());
    }

    Ok(public_keys)
}

fn generate_limited_access_key_data(
    pub_keys: &[String],
    receiver_id: &AccountId,
    method_names: &str,
) -> Vec<serde_json::Value> {
    pub_keys
        .iter()
        .map(|pk| {
            json!({
                "public_key": pk,
                "allowance": "0",
                "receiver_id": receiver_id,
                "method_names": method_names,
            })
        })
        .collect()
}

#[test_log::test(tokio::test)]
async fn test_add_5_different_faks_and_limited_access_keys() -> Result<()> {
    let (_sandbox, network, root_id, _root_signer, creator_id, creator_signer) =
        setup_sandbox().await?;

    let public_keys = generate_key_pairs(10)?;
    let new_account_id: AccountId = format!("test1.{}", root_id).parse()?;

    // Check that the new account doesn't exist yet (will fail if exists)
    Tokens::account(new_account_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await
        .expect_err("Account should not exist yet");

    let limited_access_keys = &public_keys[0..5];
    let full_access_keys = &public_keys[5..10];

    let limited_keys_data = generate_limited_access_key_data(
        limited_access_keys,
        &root_id,
        "create_account_advanced,bar",
    );

    // Create account with both types of keys
    assert!(
        Contract(root_id.clone())
            .call_function(
                "create_account_advanced",
                json!({
                    "new_account_id": new_account_id,
                    "options": {
                        "limited_access_keys": limited_keys_data,
                        "full_access_keys": full_access_keys.to_vec(),
                    }
                }),
            )
            .transaction()
            .deposit(NearToken::from_near(2))
            .gas(NearGas::from_tgas(30))
            .with_signer(creator_id, creator_signer)
            .send_to(&network)
            .await?
            .assert_success()
            .json::<bool>()?,
        "Account creation with a mix of limited and full access keys must succeed"
    );

    // Verify the new account exists
    let account_balance = Tokens::account(new_account_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await
        .expect("Account should exist now");

    // Check balance
    assert!(
        account_balance.total <= NearToken::from_near(2),
        "Balance should be <= 2 NEAR"
    );
    assert!(
        account_balance.total >= NearToken::from_millinear(1900),
        "Balance should be >= 1.9 NEAR"
    );

    Ok(())
}

#[test_log::test(tokio::test)]
async fn test_deploy_nft_contract_without_keys() -> Result<()> {
    let (_sandbox, network, root_id, _root_signer, creator_id, creator_signer) =
        setup_sandbox().await?;

    let new_account_id: AccountId = format!("test2.{}", root_id).parse()?;

    // Check that the new account doesn't exist yet
    Tokens::account(new_account_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await
        .expect_err("Account should not exist yet");

    // Deploy NFT tutorial contract (same as original TypeScript test)
    let contract_bytes: Vec<u8> = NFT_TUTORIAL_WASM.to_vec();

    // Create account with NFT contract
    Contract(root_id.clone())
        .call_function(
            "create_account_advanced",
            json!({
                "new_account_id": new_account_id,
                "options": {
                    "contract_bytes": contract_bytes,
                }
            }),
        )
        .transaction()
        .deposit(NearToken::from_near(10))
        .gas(NearGas::from_tgas(250))
        .with_signer(creator_id.clone(), creator_signer.clone())
        .send_to(&network)
        .await?
        .assert_success();

    // Verify the new account exists
    Tokens::account(new_account_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await
        .expect("Account should exist now");

    // Initialize the NFT contract with default metadata
    Contract(new_account_id.clone())
        .call_function(
            "new_default_meta",
            json!({
                "owner_id": creator_id,
            }),
        )
        .transaction()
        .with_signer(creator_id, creator_signer)
        .send_to(&network)
        .await?
        .assert_success();

    // Verify NFT metadata matches expected values (including GOTEAM symbol)
    let metadata = Contract(new_account_id.clone())
        .call_function("nft_metadata", json!({}))
        .read_only()
        .fetch_from(&network)
        .await?;

    // Verify the NFT metadata matches expected values
    let metadata_json: &serde_json::Value = &metadata.data;
    assert_eq!(metadata_json["spec"], "nft-1.0.0", "NFT spec should match");
    assert_eq!(
        metadata_json["name"], "NFT Tutorial Contract",
        "NFT name should match"
    );
    assert_eq!(
        metadata_json["symbol"], "GOTEAM",
        "NFT symbol should be GOTEAM"
    );
    assert_eq!(
        metadata_json["icon"],
        serde_json::Value::Null,
        "NFT icon should be null"
    );
    assert_eq!(
        metadata_json["base_uri"],
        serde_json::Value::Null,
        "NFT base_uri should be null"
    );
    assert_eq!(
        metadata_json["reference"],
        serde_json::Value::Null,
        "NFT reference should be null"
    );
    assert_eq!(
        metadata_json["reference_hash"],
        serde_json::Value::Null,
        "NFT reference_hash should be null"
    );

    Ok(())
}

#[test_log::test(tokio::test)]
async fn test_add_2_types_of_access_keys_with_same_public_key() -> Result<()> {
    let (_sandbox, network, root_id, _root_signer, creator_id, creator_signer) =
        setup_sandbox().await?;

    let public_keys = generate_key_pairs(1)?;
    let new_account_id: AccountId = format!("test3.{}", root_id).parse()?;

    // Check that the new account doesn't exist yet
    Tokens::account(new_account_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await
        .expect_err("Account should not exist yet");

    let creator_balance_before = Tokens::account(creator_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await?;

    let limited_keys_data =
        generate_limited_access_key_data(&public_keys, &root_id, "create_account_advanced");

    // Try to create account with FAK and limited access key with same public key
    assert!(
        !Contract(root_id.clone())
            .call_function(
                "create_account_advanced",
                json!({
                    "new_account_id": new_account_id,
                    "options": {
                        "limited_access_keys": limited_keys_data,
                        "full_access_keys": public_keys,
                    }
                }),
            )
            .transaction()
            .deposit(NearToken::from_near(2))
            .gas(NearGas::from_tgas(25))
            .with_signer(creator_id.clone(), creator_signer)
            .send_to(&network)
            .await?
            .assert_success()
            .json::<bool>()?,
        "Account creation with an overlaping mix of limited and full access keys must fail"
    );

    // Verify the account was not created
    Tokens::account(new_account_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await
        .expect_err("Account should not be created");

    // Check that money was refunded to creator
    let creator_balance_after = Tokens::account(creator_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await?;

    // Calculate the difference (should be minimal, just gas fees)
    let balance_diff = creator_balance_before
        .total
        .saturating_sub(creator_balance_after.total);

    // Should only lose gas fees (less than 0.01 NEAR)
    assert!(
        balance_diff < NearToken::from_millinear(10),
        "Creator should get refund minus gas fees"
    );

    Ok(())
}

#[test_log::test(tokio::test)]
async fn test_create_account_with_global_contract_hash() -> Result<()> {
    let (_sandbox, network, root_id, root_signer, creator_id, creator_signer) =
        setup_sandbox().await?;

    let global_contract_account_id: AccountId = format!("global.{}", root_id).parse()?;
    Account::create_account(global_contract_account_id.clone())
        .fund_myself(
            root_id.clone(),
            NearToken::from_near(1)
                .saturating_div(10_000)
                .saturating_mul(NFT_TUTORIAL_WASM.len() as u128 + 30)
                // Covers gas and the account's own storage.
                .saturating_add(NearToken::from_near(1)),
        )
        .with_public_key(root_signer.get_public_key().await?)
        .with_signer(root_signer.clone())
        .send_to(&network)
        .await?
        .assert_success();

    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(NFT_TUTORIAL_WASM);
    let code_hash_bytes = hasher.finalize();
    let code_hash = bs58::encode(&code_hash_bytes).into_string();

    Contract::deploy_global_contract_code(NFT_TUTORIAL_WASM.to_vec())
        .as_hash()
        .with_signer(global_contract_account_id, root_signer)
        .send_to(&network)
        .await?
        .assert_success();

    let new_account_id: AccountId = format!("test_global.{}", root_id).parse()?;

    // Check that the new account doesn't exist yet
    Tokens::account(new_account_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await
        .expect_err("Account should not exist yet");

    // Generate a public key for the new account
    let new_account_key = signer::generate_secret_key()?;
    let new_account_public_key = new_account_key.public_key();

    // Create account with global contract hash and a full access key
    assert!(
        Contract(root_id.clone())
            .call_function(
                "create_account_advanced",
                json!({
                    "new_account_id": new_account_id.clone(),
                    "options": {
                        "use_global_contract_hash": code_hash,
                        "full_access_keys": [new_account_public_key.to_string()],
                    }
                }),
            )
            .transaction()
            // Named accounts on NEAR need to reserve the storage for the account metadata and
            // access keys, so we need to include the deposit for the account. Yet, it does not
            // require to reserve the storage for the contract code if we use global contract, so
            // 0.05 NEAR covers that plus prepaid gas for the follow-up init call.
            .deposit(NearToken::from_millinear(50))
            .gas(NearGas::from_tgas(25))
            .with_signer(creator_id, creator_signer)
            .send_to(&network)
            .await?
            .assert_success()
            .json::<bool>()?,
        "Account creation with existing global contract hash must succeed"
    );

    // Test 1: Verify the account exists and was created successfully
    let account_balance = Tokens::account(new_account_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await
        .expect("Account should exist with global contract");

    // Verify storage usage is minimal (confirming it's using global contract)
    // The storage_usage field shows how much storage the account is using
    // With a global contract, this should be very small (just account data, not contract code)
    assert!(
        account_balance.storage_usage < 300, // Should be just account metadata, not the ~302KB contract code
        "Storage usage should be minimal for global contract. Found: {} bytes. \
         A regular contract deployment would use ~302KB, but global contracts share storage.",
        account_balance.storage_usage
    );

    // Test 2: Verify the contract is actually deployed by interacting with it
    // Initialize the NFT contract
    Contract(new_account_id.clone())
        .call_function(
            "new_default_meta",
            json!({
                "owner_id": new_account_id.to_string()
            }),
        )
        .transaction()
        .gas(NearGas::from_tgas(30))
        .with_signer(
            new_account_id.clone(),
            Signer::from_secret_key(new_account_key.clone())?,
        )
        .send_to(&network)
        .await?
        .assert_success();

    // Verify we can call a view method after initialization
    let metadata_result = Contract(new_account_id.clone())
        .call_function("nft_metadata", json!({}))
        .read_only::<serde_json::Value>()
        .fetch_from(&network)
        .await?;

    // Verify the metadata has expected fields
    assert!(
        metadata_result.data.get("spec").is_some(),
        "NFT metadata should have a spec field"
    );

    Ok(())
}

#[test_log::test(tokio::test)]
async fn test_create_account_with_non_existing_global_contract_hash() -> Result<()> {
    let (_sandbox, network, root_id, _root_signer, creator_id, creator_signer) =
        setup_sandbox().await?;

    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(NFT_TUTORIAL_WASM);
    let code_hash_bytes = hasher.finalize();
    let code_hash = bs58::encode(&code_hash_bytes).into_string();

    let new_account_id: AccountId = format!("test_global.{}", root_id).parse()?;

    // Check that the new account doesn't exist yet
    Tokens::account(new_account_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await
        .expect_err("Account should not exist yet");

    // Create account with global contract hash
    let balance_before = Tokens::account(creator_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await?
        .total;
    // near-api 0.8.7 cannot decode nearcore 2.14's `GlobalContractDoesNotExist` receipt
    // failure, so submit without waiting for execution and check the on-chain effects.
    let _ = Contract(root_id.clone())
        .call_function(
            "create_account_advanced",
            json!({
                "new_account_id": new_account_id,
                "options": {
                    "use_global_contract_hash": code_hash,
                }
            }),
        )
        .transaction()
        .deposit(NearToken::from_near(2))
        .gas(NearGas::from_tgas(25))
        .with_signer(creator_id.clone(), creator_signer)
        .wait_until(TxExecutionStatus::Included)
        .send_to(&network)
        .await?;
    wait_blocks(&network, 10).await?;
    Tokens::account(new_account_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await
        .expect_err("Account creation with non-existing global contract hash must fail");
    let balance_after = Tokens::account(creator_id)
        .near_balance()
        .fetch_from(&network)
        .await?
        .total;
    assert!(
        balance_before.saturating_sub(balance_after) < NearToken::from_millinear(10),
        "Creator should get refund minus gas fees"
    );

    Ok(())
}

#[test_log::test(tokio::test)]
async fn test_create_account_with_global_contract_account_id() -> Result<()> {
    let (_sandbox, network, root_id, root_signer, creator_id, creator_signer) =
        setup_sandbox().await?;

    let global_contract_account_id: AccountId = format!("global.{}", root_id).parse()?;
    Account::create_account(global_contract_account_id.clone())
        .fund_myself(
            root_id.clone(),
            NearToken::from_near(1)
                .saturating_div(10_000)
                .saturating_mul(NFT_TUTORIAL_WASM.len() as u128 + 30)
                // Covers gas and the account's own storage.
                .saturating_add(NearToken::from_near(1)),
        )
        .with_public_key(root_signer.get_public_key().await?)
        .with_signer(root_signer.clone())
        .send_to(&network)
        .await?
        .assert_success();

    Contract::deploy_global_contract_code(NFT_TUTORIAL_WASM.to_vec())
        .as_account_id(global_contract_account_id.clone())
        .with_signer(root_signer)
        .send_to(&network)
        .await?
        .assert_success();

    let new_account_id: AccountId = format!("test_global2.{}", root_id).parse()?;

    // Generate a public key for the new account
    let new_account_key = signer::generate_secret_key()?;
    let new_account_public_key = new_account_key.public_key();

    // Create account with global contract by account ID (referencing the deployer account) and a full access key
    assert!(
        Contract(root_id.clone())
            .call_function(
                "create_account_advanced",
                json!({
                    "new_account_id": new_account_id.clone(),
                    "options": {
                        "use_global_contract_account_id": global_contract_account_id,
                        "full_access_keys": [new_account_public_key.to_string()],
                    }
                }),
            )
            .transaction()
            // Named accounts on NEAR need to reserve the storage for the account metadata and
            // access keys, so we need to include the deposit for the account. Yet, it does not
            // require to reserve the storage for the contract code if we use global contract, so
            .deposit(NearToken::from_millinear(50))
            .gas(NearGas::from_tgas(25))
            .with_signer(creator_id, creator_signer)
            .send_to(&network)
            .await?
            .assert_success()
            .json::<bool>()?,
        "Account creation with existing global contract id must succeed"
    );

    // Test 1: Verify the account exists and was created successfully
    let account_balance = Tokens::account(new_account_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await
        .expect("Account should exist with global contract by account ID");

    // Verify storage usage is minimal (confirming it's using global contract)
    // The storage_usage field shows how much storage the account is using
    // With a global contract, this should be very small (just account data, not contract code)
    assert!(
        account_balance.storage_usage < 300, // Should be just account metadata, not the ~302KB contract code
        "Storage usage should be minimal for global contract by account ID. Found: {} bytes. \
         A regular contract deployment would use ~302KB, but global contracts share storage.",
        account_balance.storage_usage
    );

    // Test 2: Verify the contract is actually deployed by interacting with it
    // Initialize the NFT contract
    Contract(new_account_id.clone())
        .call_function(
            "new_default_meta",
            json!({
                "owner_id": new_account_id.to_string()
            }),
        )
        .transaction()
        .gas(NearGas::from_tgas(30))
        .with_signer(
            new_account_id.clone(),
            Signer::from_secret_key(new_account_key.clone())?,
        )
        .send_to(&network)
        .await?
        .assert_success();

    // Verify we can call a view method after initialization
    let metadata_result = Contract(new_account_id.clone())
        .call_function("nft_metadata", json!({}))
        .read_only::<serde_json::Value>()
        .fetch_from(&network)
        .await?;

    // Verify the metadata has expected fields
    assert!(
        metadata_result.data.get("spec").is_some(),
        "NFT metadata should have a spec field"
    );

    Ok(())
}

#[test_log::test(tokio::test)]
async fn test_create_account_with_non_existing_global_contract_account_id() -> Result<()> {
    let (_sandbox, network, root_id, _root_signer, creator_id, creator_signer) =
        setup_sandbox().await?;

    let global_contract_account_id: AccountId = format!("global.{}", root_id).parse()?;

    let new_account_id: AccountId = format!("test_global2.{}", root_id).parse()?;

    // Create account with global contract by account ID (referencing the deployer account)
    let balance_before = Tokens::account(creator_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await?
        .total;
    // near-api 0.8.7 cannot decode nearcore 2.14's `GlobalContractDoesNotExist` receipt
    // failure, so submit without waiting for execution and check the on-chain effects.
    let _ = Contract(root_id.clone())
        .call_function(
            "create_account_advanced",
            json!({
                "new_account_id": new_account_id,
                "options": {
                    "use_global_contract_account_id": global_contract_account_id,
                }
            }),
        )
        .transaction()
        .deposit(NearToken::from_near(2))
        .gas(NearGas::from_tgas(25))
        .with_signer(creator_id.clone(), creator_signer)
        .wait_until(TxExecutionStatus::Included)
        .send_to(&network)
        .await?;
    wait_blocks(&network, 10).await?;
    Tokens::account(new_account_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await
        .expect_err("Account creation with non-existing global contract id must fail");
    let balance_after = Tokens::account(creator_id)
        .near_balance()
        .fetch_from(&network)
        .await?
        .total;
    assert!(
        balance_before.saturating_sub(balance_after) < NearToken::from_millinear(10),
        "Creator should get refund minus gas fees"
    );

    Ok(())
}

#[test_log::test(tokio::test)]
async fn test_send_disabled_refunds_deposits_without_adding_keys() -> Result<()> {
    let (_sandbox, network, root, _root_signer, sender, sender_signer) = setup_sandbox().await?;
    let public_key = signer::generate_secret_key()?.public_key();
    let keys_before = Account(root.clone())
        .list_keys()
        .fetch_from(&network)
        .await?
        .data;
    let storage_before = Tokens::account(root.clone())
        .near_balance()
        .fetch_from(&network)
        .await?
        .storage_usage;
    for deposit in [
        NearToken::from_yoctonear(0),
        NearToken::from_yoctonear(1),
        NearToken::from_near(2),
    ] {
        let before = Tokens::account(sender.clone())
            .near_balance()
            .fetch_from(&network)
            .await?
            .total;
        let result = Contract(root.clone())
            .call_function("send", json!({"public_key": public_key}))
            .transaction()
            .deposit(deposit)
            .gas(NearGas::from_tgas(30))
            .with_signer(sender.clone(), sender_signer.clone())
            .send_to(&network)
            .await?;
        let Err(error) = result.into_result() else {
            panic!("send must reject every deposit");
        };
        assert!(format!("{error:?}").contains("Linkdrop creation and top-ups are disabled"));
        // Deposit and gas refunds can follow the function's failure receipt.
        let height = near_api::Chain::block_number().fetch_from(&network).await?;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while near_api::Chain::block_number().fetch_from(&network).await? < height + 5 {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            Ok::<(), anyhow::Error>(())
        })
        .await??;
        let after = Tokens::account(sender.clone())
            .near_balance()
            .fetch_from(&network)
            .await?
            .total;
        assert!(
            before.saturating_sub(after) < NearToken::from_millinear(10),
            "Sender must lose only gas fees"
        );
        assert_eq!(
            Account(root.clone())
                .list_keys()
                .fetch_from(&network)
                .await?
                .data,
            keys_before
        );
        assert_eq!(
            Tokens::account(root.clone())
                .near_balance()
                .fetch_from(&network)
                .await?
                .storage_usage,
            storage_before
        );
        assert!(
            Contract(root.clone())
                .call_function("get_key_balance", json!({"key": public_key}))
                .read_only::<NearToken>()
                .fetch_from(&network)
                .await
                .is_err()
        );
    }
    Ok(())
}

/// Returns the access keys of `account_id` straight from RPC, as strings.
///
/// Queried without near-api, which (as of 0.8.7) cannot decode ML-DSA-65 key handles.
async fn raw_access_keys(network: &NetworkConfig, account_id: &AccountId) -> Result<Vec<String>> {
    let response: serde_json::Value = reqwest::Client::new()
        .post(network.rpc_endpoints[0].url.clone())
        .json(&json!({
            "jsonrpc": "2.0",
            "id": "0",
            "method": "query",
            "params": {
                "request_type": "view_access_key_list",
                "finality": "final",
                "account_id": account_id,
            },
        }))
        .send()
        .await?
        .json()
        .await?;
    let keys = response["result"]["keys"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("unexpected RPC response: {response}"))?;
    Ok(keys
        .iter()
        .map(|key| key["public_key"].as_str().unwrap_or_default().to_string())
        .collect())
}

/// Returns an `ml-dsa-65:` public key and the `ml-dsa-65-hash:` handle nearcore stores for it.
fn generate_ml_dsa_65_key() -> (String, String) {
    let public_key =
        near_crypto::SecretKey::from_random(near_crypto::KeyType::MLDSA65).public_key();
    let handle = near_crypto::PublicKeyHandle::from(&public_key).to_string();
    (public_key.to_string(), handle)
}

#[test_log::test(tokio::test)]
async fn test_create_account_with_ml_dsa_65_keys() -> Result<()> {
    let (_sandbox, network, root_id, _root_signer, creator_id, creator_signer) =
        setup_sandbox().await?;

    // `create_account` with an ML-DSA-65 full access key.
    let (public_key, handle) = generate_ml_dsa_65_key();
    assert!(public_key.starts_with("ml-dsa-65:"));
    let new_account_id: AccountId = format!("mldsa.{}", root_id).parse()?;
    assert!(
        Contract(root_id.clone())
            .call_function(
                "create_account",
                json!({"new_account_id": new_account_id, "new_public_key": public_key}),
            )
            .transaction()
            .deposit(NearToken::from_near(1))
            // Decoding a base58 ML-DSA-65 key (1952 bytes) in the contract costs ~55 Tgas,
            // compared with ~3 Tgas for an ed25519 key.
            .gas(NearGas::from_tgas(100))
            .with_signer(creator_id.clone(), creator_signer.clone())
            .send_to(&network)
            .await?
            .assert_success()
            .json::<bool>()?,
        "create_account must accept an ML-DSA-65 key"
    );
    assert_eq!(
        raw_access_keys(&network, &new_account_id).await?,
        vec![handle]
    );

    // `create_account_advanced` with ML-DSA-65 full and function-call access keys.
    let (full_key, full_handle) = generate_ml_dsa_65_key();
    let (limited_key, limited_handle) = generate_ml_dsa_65_key();
    let new_account_id: AccountId = format!("mldsa-advanced.{}", root_id).parse()?;
    assert!(
        Contract(root_id.clone())
            .call_function(
                "create_account_advanced",
                json!({
                    "new_account_id": new_account_id,
                    "options": {
                        "full_access_keys": [full_key],
                        "limited_access_keys": [{
                            "public_key": limited_key,
                            "allowance": "250000000000000000000000",
                            "receiver_id": root_id,
                            "method_names": "",
                        }],
                    },
                }),
            )
            .transaction()
            .deposit(NearToken::from_near(1))
            .gas(NearGas::from_tgas(150))
            .with_signer(creator_id, creator_signer)
            .send_to(&network)
            .await?
            .assert_success()
            .json::<bool>()?,
        "create_account_advanced must accept ML-DSA-65 keys"
    );
    let mut keys = raw_access_keys(&network, &new_account_id).await?;
    keys.sort();
    let mut expected = vec![full_handle, limited_handle];
    expected.sort();
    assert_eq!(keys, expected);

    Ok(())
}

/// Fetches the contract code currently deployed to `account_id` on mainnet.
async fn fetch_mainnet_code(account_id: &str) -> Result<Vec<u8>> {
    use base64::Engine;
    let response: serde_json::Value = reqwest::Client::new()
        .post(NetworkConfig::mainnet().rpc_endpoints[0].url.clone())
        .json(&json!({
            "jsonrpc": "2.0",
            "id": "0",
            "method": "query",
            "params": {
                "request_type": "view_code",
                "finality": "final",
                "account_id": account_id,
            },
        }))
        .send()
        .await?
        .json()
        .await?;
    let code_base64 = response["result"]["code_base64"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("unexpected view_code response: {response}"))?;
    eprintln!(
        "Fetched mainnet code of {account_id} (hash {}, block {})",
        response["result"]["hash"], response["result"]["block_height"],
    );
    Ok(base64::engine::general_purpose::STANDARD.decode(code_base64)?)
}

async fn key_balance(
    network: &NetworkConfig,
    contract_id: &AccountId,
    key: &str,
) -> Result<NearToken> {
    Ok(Contract(contract_id.clone())
        .call_function("get_key_balance", json!({"key": key}))
        .read_only::<NearToken>()
        .fetch_from(network)
        .await?
        .data)
}

/// Fills the linkdrop contract currently deployed on mainnet with drops, upgrades it in place to
/// the new code without a migration, and checks that the existing state is still readable and
/// claimable.
#[test_log::test(tokio::test)]
async fn test_state_compatibility_with_mainnet_contract() -> Result<()> {
    let (_sandbox, network, root_id, root_signer, creator_id, creator_signer) =
        setup_sandbox().await?;

    // Clone the mainnet contract into a fresh account.
    let mainnet_code = fetch_mainnet_code(MAINNET_LINKDROP_ACCOUNT).await?;
    let linkdrop_id: AccountId = format!("linkdrop.{}", root_id).parse()?;
    let linkdrop_key = signer::generate_secret_key()?;
    Account::create_account(linkdrop_id.clone())
        .fund_myself(root_id.clone(), NearToken::from_near(20))
        .with_public_key(linkdrop_key.public_key())
        .with_signer(root_signer.clone())
        .send_to(&network)
        .await?
        .assert_success();
    let linkdrop_signer = Signer::from_secret_key(linkdrop_key)?;
    Contract::deploy(linkdrop_id.clone())
        .use_code(mainnet_code)
        .with_init_call("new", json!({}))?
        .with_signer(linkdrop_signer.clone())
        .send_to(&network)
        .await?
        .assert_success();

    // Fill it with drops through the old `send`, including a top-up and a secp256k1 key.
    let claim_key = signer::generate_secret_key()?;
    let create_and_claim_key = signer::generate_secret_key()?;
    let untouched_key = signer::generate_secret_key()?;
    let secp256k1_key = near_crypto::SecretKey::from_random(near_crypto::KeyType::SECP256K1)
        .public_key()
        .to_string();
    let mut drops = vec![
        (claim_key.public_key().to_string(), NearToken::from_near(1)),
        (
            create_and_claim_key.public_key().to_string(),
            NearToken::from_near(2),
        ),
        (secp256k1_key, NearToken::from_near(3)),
        (
            untouched_key.public_key().to_string(),
            NearToken::from_millinear(1500),
        ),
        // Top-up of an existing drop.
        (
            create_and_claim_key.public_key().to_string(),
            NearToken::from_millinear(500),
        ),
    ];
    for (i, (key, amount)) in drops.iter().enumerate() {
        let result = Contract(linkdrop_id.clone())
            .call_function("send", json!({"public_key": key}))
            .transaction()
            .deposit(*amount)
            .with_signer(creator_id.clone(), creator_signer.clone())
            .send_to(&network)
            .await?
            .into_result();
        if i + 1 < drops.len() {
            result?;
        } else {
            // The old contract credits a top-up, but re-adding the existing access key fails.
            let error = format!("{:?}", result.expect_err("mainnet top-ups fail on AddKey"));
            assert!(error.contains("AddKeyAlreadyExists"), "{error}");
        }
    }
    let top_up = drops.pop().unwrap();
    drops[1].1 = drops[1].1.saturating_add(top_up.1);
    for (key, amount) in &drops {
        assert_eq!(key_balance(&network, &linkdrop_id, key).await?, *amount);
    }
    let keys_before_upgrade = raw_access_keys(&network, &linkdrop_id).await?;
    assert_eq!(
        keys_before_upgrade.len(),
        1 + 4,
        "one full access key and four drop keys"
    );

    // Upgrade to the new code without a migration.
    Contract::deploy(linkdrop_id.clone())
        .use_code(linkdrop_wasm().to_vec())
        .without_init_call()
        .with_signer(linkdrop_signer.clone())
        .send_to(&network)
        .await?
        .assert_success();

    // All existing drops are readable through both view methods.
    for (key, amount) in &drops {
        assert_eq!(key_balance(&network, &linkdrop_id, key).await?, *amount);
        let info = Contract(linkdrop_id.clone())
            .call_function("get_key_information", json!({"key": key}))
            .read_only::<serde_json::Value>()
            .fetch_from(&network)
            .await?
            .data;
        assert_eq!(info, json!({"balance": amount}));
    }
    assert_eq!(
        raw_access_keys(&network, &linkdrop_id).await?,
        keys_before_upgrade
    );

    // New drops and top-ups are rejected.
    let Err(error) = Contract(linkdrop_id.clone())
        .call_function("send", json!({"public_key": drops[0].0}))
        .transaction()
        .deposit(NearToken::from_near(1))
        .with_signer(creator_id.clone(), creator_signer.clone())
        .send_to(&network)
        .await?
        .into_result()
    else {
        panic!("send must be disabled after the upgrade");
    };
    assert!(format!("{error:?}").contains("Linkdrop creation and top-ups are disabled"));
    assert_eq!(
        key_balance(&network, &linkdrop_id, &drops[0].0).await?,
        drops[0].1
    );

    // A legacy drop can be claimed into an existing account with its function call key.
    let creator_balance = Tokens::account(creator_id.clone())
        .near_balance()
        .fetch_from(&network)
        .await?
        .total;
    Contract(linkdrop_id.clone())
        .call_function("claim", json!({"account_id": creator_id}))
        .transaction()
        .gas(NearGas::from_tgas(100))
        .with_signer(linkdrop_id.clone(), Signer::from_secret_key(claim_key)?)
        .send_to(&network)
        .await?
        .assert_success();
    wait_blocks(&network, 5).await?;
    assert_eq!(
        Tokens::account(creator_id.clone())
            .near_balance()
            .fetch_from(&network)
            .await?
            .total,
        creator_balance.saturating_add(drops[0].1)
    );

    // Another legacy drop (with a top-up) can create a new account with an ML-DSA-65 key.
    let (new_public_key, new_key_handle) = generate_ml_dsa_65_key();
    let claimed_account_id: AccountId = format!("claimed.{}", linkdrop_id).parse()?;
    assert!(
        Contract(linkdrop_id.clone())
            .call_function(
                "create_account_and_claim",
                json!({"new_account_id": claimed_account_id, "new_public_key": new_public_key}),
            )
            .transaction()
            .gas(NearGas::from_tgas(150))
            .with_signer(
                linkdrop_id.clone(),
                Signer::from_secret_key(create_and_claim_key)?,
            )
            .send_to(&network)
            .await?
            .assert_success()
            .json::<bool>()?
    );
    assert_eq!(
        Tokens::account(claimed_account_id.clone())
            .near_balance()
            .fetch_from(&network)
            .await?
            .total,
        drops[1].1
    );
    assert_eq!(
        raw_access_keys(&network, &claimed_account_id).await?,
        vec![new_key_handle]
    );

    // Claimed drops and their keys are gone; the remaining drops are intact.
    for (key, _) in &drops[..2] {
        assert!(key_balance(&network, &linkdrop_id, key).await.is_err());
    }
    for (key, amount) in &drops[2..] {
        assert_eq!(key_balance(&network, &linkdrop_id, key).await?, *amount);
    }
    let keys_after = raw_access_keys(&network, &linkdrop_id).await?;
    assert_eq!(keys_after.len(), 1 + 2);
    for (key, _) in &drops[..2] {
        assert!(!keys_after.contains(key));
    }

    Ok(())
}
