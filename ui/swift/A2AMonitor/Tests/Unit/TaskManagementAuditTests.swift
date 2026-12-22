import XCTest
@testable import A2AMonitor

final class TaskManagementAuditTests: XCTestCase {
    func testCompletedTaskWithNonEmptyErrorReportsFailedEffectiveStatus() throws {
        let json = """
        {
          "id": "task-err-1",
          "title": "Build",
          "prompt": "Run checks",
          "workspace_id": "ws-1",
          "status": "completed",
          "error": "Backend is disabled"
        }
        """
        let task = try JSONDecoder().decode(AgentTask.self, from: Data(json.utf8))
        XCTAssertEqual(task.status, .completed)
        XCTAssertEqual(task.effectiveStatus, .failed)
        XCTAssertEqual(task.nextStep, "Review failure")
    }

    func testCompletedTaskWithWhitespaceErrorStaysCompleted() throws {
        let json = """
        {
          "id": "task-ok-1",
          "title": "Build",
          "prompt": "Run checks",
          "workspace_id": "ws-1",
          "status": "completed",
          "result": "All green",
          "error": "   "
        }
        """
        let task = try JSONDecoder().decode(AgentTask.self, from: Data(json.utf8))
        XCTAssertEqual(task.effectiveStatus, .completed)
        XCTAssertEqual(task.nextStep, "Read result")
    }

    @MainActor
    func testSessionsStopped409MapsToKillSwitchError() async {
        let cfg = URLSessionConfiguration.ephemeral
        cfg.protocolClasses = [KillSwitchConflictProtocol.self]
        let client = A2AClient(baseURL: "https://api.invalid", session: URLSession(configuration: cfg))
        do {
            _ = try await client.createTask(
                codebaseId: "ws-1",
                title: "Blocked",
                description: "Should fail with kill switch",
                priority: .normal,
                context: nil
            )
            XCTFail("Expected sessionsStopped error")
        } catch A2AError.sessionsStopped {
            // Expected
        } catch {
            XCTFail("Unexpected error: \(error)")
        }
    }
}

private final class KillSwitchConflictProtocol: URLProtocol {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        let response = HTTPURLResponse(
            url: request.url!,
            statusCode: 409,
            httpVersion: nil,
            headerFields: ["Content-Type": "application/json"]
        )!
        let body = Data(#"{"error":"sessions_stopped","detail":"Tenant kill switch is active"}"#.utf8)
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: body)
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}
