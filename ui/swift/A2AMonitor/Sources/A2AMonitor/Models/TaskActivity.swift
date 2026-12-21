import Foundation

/// The workspace stream emits one JSON data line per event and replays on reconnect.
struct TaskActivity {
    let workspace: String
    let taskID: String
    private(set) var items: [String] = []
    private var event = ""

    init(workspace: String, taskID: String) {
        self.workspace = workspace
        self.taskID = taskID
    }

    @discardableResult
    mutating func read(_ line: String) -> Bool {
        if line.hasPrefix("event:") {
            event = line.dropFirst(6).trimmingCharacters(in: .whitespaces)
        }
        guard line.hasPrefix("data:") else { return false }
        defer { event = "" }
        guard let object = try? JSONSerialization.jsonObject(with: Data(line.dropFirst(5).utf8)),
              let frame = object as? [String: Any],
              frame["task_id"] as? String == taskID,
              frame["workspace_id"] == nil || frame["workspace_id"] as? String == workspace
        else { return false }

        func field(_ key: String) -> String {
            (frame[key] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        }
        let label: String
        switch event {
        case "tool", "part.tool":
            let name = field(event == "tool" ? "tool" : "tool_name")
            guard !name.isEmpty else { return false }
            let state = frame["state"] as? [String: Any]
            let status = frame["status"] as? String ?? state?["status"] as? String
            let failed = status == "error" || status == "failed"
            label = (failed ? "Tool failed · " : "Tool · ") + String(name.prefix(64))
        case "part.step-start": label = "Step started"
        case "part.step-finish": label = "Step finished"
        case "part.text" where !field("text").isEmpty || !field("delta").isEmpty: label = "Output received"
        case "message" where field("type") == "error": label = "Error reported"
        case "message", "text":
            guard !field("content").isEmpty else { return false }
            label = "Output received"
        case "status" where field("type") == "step_start": label = "Step started"
        case "status" where field("type") == "step_finish": label = "Step finished"
        case "status" where !field("status").isEmpty: label = "Status changed"
        default: return false
        }
        guard items.first != label else { return false }
        items.removeAll { $0 == label }
        items.insert(label, at: 0)
        if items.count > 3 { items.removeLast() }
        return true
    }
}
