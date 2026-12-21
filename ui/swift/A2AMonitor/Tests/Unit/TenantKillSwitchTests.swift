import XCTest
@testable import A2AMonitor

final class TenantKillSwitchTests: XCTestCase {
    func testDecodesKillSwitchStateAndFormatsSummary() throws {
        let json = """
        {
          "tenant_id": "tenant-quantum-forge",
          "enabled": true,
          "active_sessions": 2,
          "pending_cancellations": 1,
          "sessions_changed": 3
        }
        """
        let state = try JSONDecoder().decode(TenantKillSwitchState.self, from: Data(json.utf8))
        XCTAssertTrue(state.isValid)
        XCTAssertEqual(state.tenantId, "tenant-quantum-forge")
        XCTAssertTrue(state.enabled)
        XCTAssertEqual(
            state.statusSummary,
            "tenant-quantum-forge · New sessions blocked · 2 active sessions · 3 marked stopped · 1 pending cancellation"
        )
    }

    func testRejectsEmptyTenantOrNegativePendingCancellations() throws {
        let bad = TenantKillSwitchState(
            tenantId: "  ",
            enabled: false,
            activeSessions: 0,
            pendingCancellations: 0,
            sessionsChanged: nil
        )
        XCTAssertFalse(bad.isValid)

        let negative = TenantKillSwitchState(
            tenantId: "tenant-1",
            enabled: false,
            activeSessions: nil,
            pendingCancellations: -1,
            sessionsChanged: nil
        )
        XCTAssertFalse(negative.isValid)
    }

    func testErrorMessagesMatchAPIStatusCodes() {
        XCTAssertEqual(
            TenantKillSwitchError.httpStatus(403, isMutation: false).errorDescription,
            "Tenant administrator permission is required. (HTTP 403)"
        )
        XCTAssertEqual(
            TenantKillSwitchError.httpStatus(404, isMutation: false).errorDescription,
            "The API is missing the session control endpoint. (HTTP 404)"
        )
        XCTAssertEqual(
            TenantKillSwitchError.httpStatus(503, isMutation: true).errorDescription,
            "Change unconfirmed. Check status before trying again. (HTTP 503)"
        )
    }
}
