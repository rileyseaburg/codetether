use codetether_api::{
    http::client::LocalClient,
    json::{self, Value},
    vault_transit::Signer,
};
use std::{
    io::Write,
    net::SocketAddr,
    process::{Command, Stdio},
    time::Duration,
};
fn vault(address: SocketAddr, args: &[&str]) -> Vec<u8> {
    let output = Command::new(
        std::env::var_os("CODETETHER_VAULT_TEST_BINARY").unwrap_or_else(|| "vault".into()),
    )
    .env_clear()
    .env("PATH", std::env::var_os("PATH").unwrap_or_default())
    .env("VAULT_ADDR", format!("http://{address}"))
    .env("VAULT_TOKEN", "synthetic-vault-token")
    .args(args)
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "isolated Vault test operation failed"
    );
    output.stdout
}
pub fn exercise(address: SocketAddr) {
    vault(address, &["secrets", "enable", "-path=transit", "transit"]);
    vault(
        address,
        &["write", "transit/keys/native-github", "type=rsa-2048"],
    );
    let signer = Signer::new(
        LocalClient::new(address, Duration::from_secs(5)).unwrap(),
        "synthetic-vault-token".into(),
        "transit".into(),
        "native-github".into(),
        1,
    )
    .unwrap();
    for rotated in [false, true] {
        if rotated {
            vault(
                address,
                &["write", "-f", "transit/keys/native-github/rotate"],
            );
        }
        let signature = signer.sign(b"hello", || true).unwrap();
        assert_eq!(signature.len(), 256);
        let mut encode = Command::new("base64")
            .args(["-w", "0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        encode.stdin.take().unwrap().write_all(&signature).unwrap();
        let encoded = encode.wait_with_output().unwrap();
        assert!(encoded.status.success());
        let encoded = String::from_utf8(encoded.stdout).unwrap();
        let result = vault(
            address,
            &[
                "write",
                "-format=json",
                "transit/verify/native-github",
                "input=aGVsbG8=",
                "signature_algorithm=pkcs1v15",
                "hash_algorithm=sha2-256",
                &format!("signature=vault:v1:{encoded}"),
            ],
        );
        let Value::Object(result) = json::parse(std::str::from_utf8(&result).unwrap()).unwrap()
        else {
            panic!()
        };
        let Value::Object(data) = &result["data"] else {
            panic!()
        };
        assert_eq!(data["valid"], Value::Bool(true));
    }
}
