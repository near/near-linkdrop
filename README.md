# LinkDrop contract

**New linkdrops and top-ups are disabled.** Calls to `send` fail with
`Linkdrop creation and top-ups are disabled`; the runtime refunds attached deposits.
Existing drops remain claimable. Direct account creation methods are unchanged.
The workflow below describes legacy drops created before `send` was disabled.

LinkDrop contract allows any user to create a link that their friends can use to claim tokens even if they don't have an account yet.

The way it works:

Sender, that has NEAR:
- Creates a new key pair `(pk1, privkey1)`.
- Calls `linkdrop.send(pk1)` with attached balance of NEAR that they want to send.
- Sends a link to any supported wallet app with `privkey1` as part of URL.

Receiver, that doesn't have NEAR:
- Receives link to the wallet with `privkey1`.
- Wallet creates new key pair for this user (or they generate it via HSM) `(pk2, privkey2)`.
- Enters the `new_account_id` receiver want for their new account.
- Wallet creates a transaction to `linkdrop.create_account_and_claim(new_account_id, pk2)`.
- Contract creates new account with `new_account_id` name and `pk2` as full access key and transfers NEAR that Sender sent.

If Receiver already has account (or Sender wants to get back the money):
- Sign tx with `privkey1` to call `linkdrop.claim()`, which transfers money to signer's account.

## Advanced Account Creation

The contract also supports advanced account creation through the `create_account_advanced` method, which allows creating accounts with:

- Custom access keys (full or limited)
- Contract deployment (regular or global contracts)

`create_account`, `create_account_and_claim` and `create_account_advanced` accept `ed25519`,
`secp256k1` and `ml-dsa-65` public keys. Decoding an `ml-dsa-65` key costs about 55 TGas
per key, so attach enough gas (e.g. 100 TGas for `create_account` with one ML-DSA-65 key).

### Example Usage

```javascript
// Deploy a new contract
await contract.create_account_advanced(
  "newaccount.near",
  {
    contract_bytes_base64: "base64_encoded_wasm_file"
  }
);

// Use an existing global contract by hash
await contract.create_account_advanced(
  "newaccount.near",
  {
    use_global_contract_hash: hashBytes  // 32-byte hash
  }
);

// Use an existing global contract by deployer account
await contract.create_account_advanced(
  "newaccount.near",
  {
    use_global_contract_account_id: "deployer.near"
  }
);
```

**Note**: Only one contract deployment option can be specified at a time. The options are mutually exclusive.
