import XCTest
@testable import A2AMonitor

final class ServerEndpointTests: XCTestCase {
    func testRecommendedEndpointIsFirstPreset() {
        XCTAssertEqual(ServerEndpoint.recommended.url, "https://api.codetether.run")
        XCTAssertTrue(ServerEndpoint.recommended.isRecommended)
        XCTAssertEqual(ServerEndpoint.presets.first, ServerEndpoint.recommended)
    }

    func testNormalizedURLTrimsWhitespaceAndTrailingSlashes() {
        XCTAssertEqual(
            ServerEndpoint.normalizedURL("  https://api.codetether.run///  "),
            "https://api.codetether.run"
        )
        XCTAssertEqual(
            ServerEndpoint.normalizedURL("http://localhost:8000/"),
            "http://localhost:8000"
        )
        XCTAssertEqual(ServerEndpoint.normalizedURL("   "), "")
    }

    func testMatchingPresetRecognizesKnownServers() {
        XCTAssertEqual(
            ServerEndpoint.matchingPreset(for: "https://API.CODETETHER.RUN/"),
            ServerEndpoint.recommended
        )
        XCTAssertEqual(
            ServerEndpoint.matchingPreset(for: "http://localhost:8000")?.id,
            "local"
        )
        XCTAssertEqual(
            ServerEndpoint.matchingPreset(for: "http://localhost:9000/")?.id,
            "docker"
        )
        XCTAssertNil(ServerEndpoint.matchingPreset(for: "https://custom.example.com"))
    }

    func testIsCustomURLDistinguishesPresetsFromCustomHosts() {
        XCTAssertFalse(ServerEndpoint.isCustomURL("https://api.codetether.run"))
        XCTAssertFalse(ServerEndpoint.isCustomURL("http://localhost:8000/"))
        XCTAssertFalse(ServerEndpoint.isCustomURL(""))
        XCTAssertTrue(ServerEndpoint.isCustomURL("https://staging.codetether.run"))
    }
}
