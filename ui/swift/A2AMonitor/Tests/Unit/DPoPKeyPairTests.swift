import XCTest
@testable import A2AMonitor

final class DPoPKeyPairTests: XCTestCase {
    func testCanonicalHTUStripsQueryAndFragment() {
        let url = URL(string: "https://auth.quantum-forge.io/realms/quantum-forge/protocol/openid-connect/token?foo=bar#frag")!
        XCTAssertEqual(
            DPoPKeyPair.canonicalHTU(from: url),
            "https://auth.quantum-forge.io/realms/quantum-forge/protocol/openid-connect/token"
        )
    }

    func testCanonicalHTUNormalizesWSS() {
        let url = URL(string: "wss://api.codetether.run/v1/stream?token=1")!
        XCTAssertEqual(DPoPKeyPair.canonicalHTU(from: url), "https://api.codetether.run/v1/stream")
    }

    func testBase64URLStripsPaddingAndReplacesUnsafeChars() {
        let encoded = DPoPKeyPair.base64URL(Data([0xfb, 0xff, 0xfe]))
        XCTAssertFalse(encoded.contains("+"))
        XCTAssertFalse(encoded.contains("/"))
        XCTAssertFalse(encoded.contains("="))
    }
}
