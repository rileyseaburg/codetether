import XCTest
@testable import A2AMonitor

final class AgentTaskTests: XCTestCase {
    func testSharedActivityContract() throws {
        let url = try XCTUnwrap(Bundle(for: AgentTaskTests.self).url(forResource: "task-activity", withExtension: "json"))
        let samples = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [[String: Any]])
        for sample in samples {
            var activity = TaskActivity(workspace: "work", taskID: "one")
            let event = try XCTUnwrap(sample["event"] as? String)
            let data = try JSONSerialization.data(withJSONObject: XCTUnwrap(sample["data"]))
            activity.read("event: " + event)
            activity.read("data: " + String(decoding: data, as: UTF8.self))
            activity.read("")
            XCTAssertEqual(activity.items.first, sample["label"] as? String, event)
        }
    }

    func testFailureAndUnknownStatusDoNotLookQueued() throws {
        let failed = try JSONDecoder().decode(AgentTask.self, from: Data(#"{"id":"a","status":"timed_out"}"#.utf8))
        let other = try JSONDecoder().decode(AgentTask.self, from: Data(#"{"id":"b","status":"paused"}"#.utf8))
        XCTAssertEqual(failed.nextStep, "Review failure")
        XCTAssertEqual(other.status, .unknown)
    }

    func testProjectBusOnlyShowsSelectedTask() {
        var activity = TaskActivity(workspace: "work", taskID: "one")
        for line in [
            "event: tool", #"data: {"task_id":"two","tool":"foreign"}"#, "",
            "event: tool", #"data: {"workspace_id":"other","task_id":"one","tool":"foreign"}"#, "",
            "event: tool", "data: {", ""
        ] { activity.read(line) }
        XCTAssertTrue(activity.items.isEmpty)
        for line in [
            "event: status", #"data: {"task_id":"one","type":"step_start"}"#, "",
            "event: tool", #"data: {"task_id":"one","tool":"search"}"#, "",
            "event: tool", #"data: {"task_id":"one","tool":"search"}"#, "",
            "event: message", #"data: {"task_id":"one","content":"private"}"#, ""
        ] { activity.read(line) }
        XCTAssertEqual(activity.items, ["Output received", "Tool · search", "Step started"])
    }

    func testTaskResponsePreservesServerIdentity() throws {
        let data = Data(#"{"id":"server-task-123","title":"HTML proof","prompt":"Create the page","workspace_id":"workspace-1","priority":0,"status":"running"}"#.utf8)
        let task = try JSONDecoder().decode(AgentTask.self, from: data)
        XCTAssertEqual(task.id, "server-task-123")
        XCTAssertEqual(task.description, "Create the page")
        XCTAssertEqual(task.codebaseId, "workspace-1")
        XCTAssertEqual(task.priority, .normal)
        XCTAssertEqual(task.status, .working)
        let legacy = Data(#"{"id":"legacy-task","description":"Legacy prompt","codebase_id":"legacy-workspace"}"#.utf8)
        let oldTask = try JSONDecoder().decode(AgentTask.self, from: legacy)
        XCTAssertEqual(oldTask.codebaseId, "legacy-workspace")
        XCTAssertEqual(oldTask.description, "Legacy prompt")
        let error = Data(#"{"detail":"Not authenticated"}"#.utf8)
        XCTAssertThrowsError(try JSONDecoder().decode(AgentTask.self, from: error))
    }

    func testMetadataDecodingSessionPriorityAndCodableHashable() throws {
        let json = #"{"id":"t-1","title":"Sync","prompt":"Run","metadata":{"worker_session_id":"worker-sess","session_id":"base-sess","context_id":"ctx-1","target_worker_id":"w-1","target_agent_name":"AgentA","model":"gpt-4o","nested":{"ignored":true},"count":42,"flag":true}}"#
        let decoded = try JSONDecoder().decode(AgentTask.self, from: Data(json.utf8))
        XCTAssertEqual(decoded.sessionId, "worker-sess")
        XCTAssertEqual(decoded.metadata, [
            "context_id": "ctx-1",
            "target_worker_id": "w-1",
            "target_agent_name": "AgentA",
            "model": "gpt-4o"
        ])

        let fallbackJson = #"{"id":"t-2","session_id":"direct-sess","metadata":{"session_id":"meta-sess","model":42,"nested":["a"]}}"#
        let fallback = try JSONDecoder().decode(AgentTask.self, from: Data(fallbackJson.utf8))
        XCTAssertEqual(fallback.sessionId, "direct-sess")
        XCTAssertNil(fallback.metadata)

        let metaOnlySessionJson = #"{"id":"t-3","metadata":{"session_id":"only-meta-sess","other_num":123}}"#
        let metaOnlySession = try JSONDecoder().decode(AgentTask.self, from: Data(metaOnlySessionJson.utf8))
        XCTAssertEqual(metaOnlySession.sessionId, "only-meta-sess")
        XCTAssertNil(metaOnlySession.metadata)

        let encoded = try JSONEncoder().encode(decoded)
        let roundTripped = try JSONDecoder().decode(AgentTask.self, from: encoded)
        XCTAssertEqual(roundTripped, decoded)
        var set = Set<AgentTask>([decoded])
        set.insert(roundTripped)
        XCTAssertEqual(set.count, 1)
    }
}