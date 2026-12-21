using System.Text.Json;
using A2AMonitor.Models;

var cases = JsonSerializer.Deserialize<JsonElement[]>(File.ReadAllText(Path.Combine(AppContext.BaseDirectory, "task-activity.json")))!;
foreach (var sample in cases)
{
    var signal = new TaskActivity("work", "one");
    signal.ReadLine("event: " + sample.GetProperty("event").GetString());
    signal.ReadLine("data: " + sample.GetProperty("data").GetRawText());
    signal.ReadLine("");
    if (signal.Items.SingleOrDefault() != sample.GetProperty("label").GetString())
        throw new Exception($"Unexpected activity for {sample.GetProperty("event")}");
}

var activity = new TaskActivity("work", "task-1");
foreach (var line in new[] {
    "event: tool", "data: {", "",
    "event: tool", "data: {\"task_id\":\"other\",\"tool\":\"foreign\"}", "",
    "event: tool", "data: {\"task_id\":\"task-1\",\"workspace_id\":\"other\",\"tool\":\"foreign\"}", ""
}) activity.ReadLine(line);
if (activity.Items.Count != 0) throw new Exception("Unrelated activity displayed.");
foreach (var line in new[] {
    "event: status", "data: {\"task_id\":\"task-1\",\"type\":\"step_start\"}", "",
    "event: tool", "data: {\"task_id\":\"task-1\",\"tool\":\"search\"}", "",
    "event: tool", "data: {\"task_id\":\"task-1\",\"tool\":\"search\"}", "",
    "event: message", "data: {\"task_id\":\"task-1\",\"content\":\"private\"}", ""
}) activity.ReadLine(line);
if (!activity.Items.SequenceEqual(["Output received", "Tool · search", "Step started"]))
    throw new Exception("Expected distinct task activity, latest first.");

var replay = new List<ReplayEntry> { new("You", "Request"), new("Agent", "Partial result") };
var outcome = new AgentTask { Id = "one", Status = "failed", Result = "Partial result", Error = "Build failed" };
TaskHistory.AppendOutcome(replay, outcome);
if (replay.Count != 3 || replay[^1] != new ReplayEntry("Error", "Build failed") ||
    new TaskRow(outcome).NextStep != "Review failure")
    throw new Exception("Session history must retain the task failure without repeating the result.");
Console.WriteLine("Task activity and outcome checks passed.");

var scoped = TaskPage.Create([new AgentTask { Id = "t", WorkspaceId = "w" }, new AgentTask { Id = "other" }],
    "payments", "", "Created", true, 1, 10, new Dictionary<string, string> { ["w"] = "Payments" });
if (scoped.Total != 1 || scoped.Rows[0].Context != "Awaiting start · Payments")
    throw new Exception("Workspace names should be searchable and visible on the matching row.");

// A numeric priority on the first task used to fail the entire list refresh.
const string response = """
    [
      {"id":"first","priority":5},
      {"id":"second","priority":"high"},
      {"id":"third","priority":null},
      {"id":"fourth"}
    ]
    """;
var options = new JsonSerializerOptions { PropertyNameCaseInsensitive = true };
var tasks = JsonSerializer.Deserialize<List<AgentTask>>(response, options)!;
if (!tasks.Select(task => task.Id).SequenceEqual(["first", "second", "third", "fourth"]))
    throw new InvalidOperationException("A task was lost during deserialization.");

var roundTrip = JsonSerializer.SerializeToElement(tasks, options);
if (roundTrip[0].GetProperty("priority").GetInt32() != 5 ||
    roundTrip[1].GetProperty("priority").GetString() != "high" ||
    roundTrip[2].GetProperty("priority").ValueKind != JsonValueKind.Null ||
    roundTrip[3].GetProperty("priority").ValueKind != JsonValueKind.Null)
    throw new InvalidOperationException("Task priorities changed during deserialization.");

Console.WriteLine("Task priorities passed for numeric, string, null and missing values.");

var queue = Enumerable.Range(1, 23).Select(n => new AgentTask {
    Id = $"t{n}", Title = $"Task {n}", Status = n % 2 == 0 ? "running" : "completed",
    Priority = JsonSerializer.SerializeToElement(n)
}).ToList();
var last = TaskPage.Create(queue, "", "", "Priority", true, 7, 10);
if (last.Number != 3 || last.Total != 23 || last.Rows.Count != 3 || last.Rows[0].Task.Id != "t3")
    throw new Exception("Sort numerically before paging and clamp the last page.");
var filtered = TaskPage.Create(queue, "TASK 2", "running", "Title", false, 1, 10);
if (filtered.Total != 3 || filtered.Rows[0].Task.Id != "t2") throw new Exception("Filter before paging.");
if (TaskPage.Create([], "", "", "Created", true, 1, 10).Rows.Count != 0) throw new Exception("Empty page.");

static JsonElement Json(string text) => JsonSerializer.Deserialize<JsonElement>(text);
var durable = TaskHistory.Output(Json("""
    {"task_id":"one","outputs":[
      {"cursor":1,"event":{"type":"message.part.updated","properties":{"part":{"type":"tool","callID":"abc","tool":"read","state":{"status":"running","input":"private"}}}}},
      {"cursor":2,"output":"{\"type\":\"step_finish\"}"}],"next_cursor":2}
    """), "one", 0);
if (durable.Events.Count(e => e.IsAction) != 2)
    throw new Exception("Missing nested worker tool or Project Bus step in replay.");
var ledger = new TaskActions("one");
if (ledger.Caption != "Sub-actions") throw new Exception("Unknown count displayed as zero.");
var bus = new TaskActivity("work", "one", entry => ledger.Add(entry));
void Frame(string name, string data)
{
    bus.ReadLine("event: " + name);
    bus.ReadLine("data: " + data);
    bus.ReadLine("");
}
Frame("part.tool", """{"task_id":"one","workspace_id":"work","call_id":"abc","tool_name":"read","status":"running","output_cursor":1}""");
Frame("status", """{"task_id":"one","type":"step_finish","action_id":"chunk:2:0","output_cursor":2}""");
Frame("part.tool", """{"task_id":"other","workspace_id":"work","tool_name":"foreign"}""");
Frame("part.tool", """{"task_id":"one","workspace_id":"other","tool_name":"foreign"}""");
Frame("part.tool", """{"session_id":"shared","tool_name":"unbound"}""");
Frame("part.text", """{"task_id":"one","delta":"text"}""");
if (ledger.Rows.Count != 2) throw new Exception("Wrong live actions or mixed task scope.");
Frame("part.tool", """{"task_id":"one","call_id":"abc","tool_name":"read","status":"error","output_cursor":3,"output":"private"}""");
ledger.Page(durable);
ledger.Page(durable);
if (ledger.Rows.Count != 2 || ledger.Rows.Last().Body != "Failed" || ledger.Caption != "Sub-actions (2+)")
    throw new Exception("Old replay duplicated or overwrote live activity.");
var projected = TaskHistory.Output(Json("""
    {"task_id":"one","outputs":[{"cursor":3,"output":"summary"}],"next_cursor":3,"has_more":false,
     "action_count":1,"actions":[{"action_id":"call:abc","type":"tool","tool_name":"read","status":"failed","output_cursor":3}]}
    """), "one", 2);
ledger.Page(projected);
if (ledger.Caption != "Sub-actions (2+)") throw new Exception("A legacy page cannot confirm a complete count.");
var fullyProjected = new TaskActions("one");
fullyProjected.Page(TaskHistory.Output(Json("""
    {"task_id":"one","outputs":[{"cursor":1,"output":"start"},{"cursor":2,"output":"running"}],"next_cursor":2,"has_more":true,
     "action_count":1,"actions":[{"action_id":"call:abc","type":"tool","tool_name":"read","status":"running","output_cursor":2}]}
    """), "one", 0));
if (fullyProjected.Caption != "Sub-actions (1+)") throw new Exception("Partial page presented as a complete count.");
fullyProjected.Page(projected);
if (fullyProjected.Caption != "Sub-actions (1)" || fullyProjected.Rows.Single().Body != "Failed")
    throw new Exception("Repeated call across pages did not update the same action.");
Frame("part.tool", """{"task_id":"one","call_id":"different","tool_name":"read","status":"running","output_cursor":4}""");
Frame("part.tool", """{"task_id":"one","call_id":"different","tool_name":"read","status":"running","output_cursor":4}""");
if (ledger.Rows.Count != 3) throw new Exception("Repeated tool names must be distinct by ID.");
var blank = new TaskActions("one");
blank.Page(TaskHistory.Output(Json("""{"task_id":"one","outputs":[],"action_count":0,"actions":[]}"""), "one", 0));
if (blank.Caption != "Sub-actions (0)") throw new Exception("Confirmed empty history lost.");
var shared = TaskHistory.Messages(Json("""
    {"messages":[{"parts":[{"type":"tool","tool":"unknown"}]},
        {"task_id":"two","tool_calls":[{"type":"tool","tool":"foreign"}]},
        {"task_id":"one","parts":[{"type":"tool","tool":"mine"}]}]}
    """), "s", "work");
foreach (var item in shared) blank.Add(item);
if (blank.Rows.Single().Label != "mine") throw new Exception("Shared session leaked into task actions.");
Console.WriteLine("Project Bus and historical task action reconciliation passed.");
var history = TaskHistory.Messages(Json("""
    {"session_id":"s","messages":[{"info":{"role":"user"},"parts":[{"type":"text","text":"Review"}]},
      {"role":"assistant","parts":[{"type":"tool","tool":"read","state":{"status":"completed","output":"ok"}},
      {"type":"text","text":"Ready"}]}]}
    """), "s", "w");
if (history.Count != 3 || !history[0].IsUser || !history[1].IsAction || history[2].Body != "Ready")
    throw new Exception("Replay must preserve conversation and tool order.");
var output = TaskHistory.Output(Json("""
    {"task_id":"t","outputs":[{"cursor":1,"output":"start"},{"cursor":2,"event":{"type":"tool_use","part":{"tool":"build","state":{"output":"done"}}}}],"next_cursor":2,"has_more":true}
    """), "t", 0);
if (output.Next != 2 || !output.More || !output.Events[1].IsAction) throw new Exception("Output cursor or action lost.");
var recorded = TaskHistory.Result("""
    {"type":"tool_use","part":{"tool":"read","state":{"status":"completed","output":"file read"}}}
    {"type":"text","part":{"text":"Reply"}}
    """);
if (recorded.Count != 2 || !recorded[0].IsAction || recorded[1].Body != "Reply") throw new Exception("Lost recorded sub-action.");
if (recorded[0].Body != "file read") throw new Exception("Full session replay lost the recorded tool output.");
var resultList = TaskHistory.Result("""[{"type":"step_start"},{"type":"tool_use","part":{"tool":"read"}},{"type":"step_finish"}]""");
if (resultList.Count(e => e.IsAction) != 3) throw new Exception("Stored event list was not replayed.");
var plainJson = """{"type":"report","value":4}""";
if (TaskHistory.Result(plainJson).Single().Body != plainJson) throw new Exception("Saved JSON result was lost.");
var raw = TaskHistory.Result("first line\nsecond line");
if (raw.Count != 1 || raw[0].Body != "first line\nsecond line") throw new Exception("Plain-text reply changed.");
var embedded = TaskHistory.Output(Json("""
    {"outputs":[{"output":"{\"type\":\"tool_use\",\"part\":{\"tool\":\"edit\"}}"}]}
    """), "t", 0);
if (embedded.Events.Single().Label != "edit") throw new Exception("Tool event nested in output was lost.");
var database = TaskHistory.Messages(Json("""
    {"messages":[{"info":{"role":"assistant","content":"Reply"},"tool_calls":[{"codetether_event_type":"tool.result","name":"inspect","output":"done"}]}]}
    """), "s", "w");
if (database.Count != 2 || database[0].Body != "Reply" || !database[1].IsAction)
    throw new Exception("Database message or tool event missing.");
var structured = TaskHistory.Output(Json("""
    {"outputs":[{"event":{"type":"tool.call","payload":{"name":"read","status":"started"}}}]}
    """), "t", 0);
if (!structured.Events.Single().IsAction) throw new Exception("Structured output lost its tool event.");
static void Reject(Action read)
{
    try { read(); } catch (InvalidDataException) { return; }
    throw new Exception("Accepted unrelated or incomplete replay.");
}
Reject(() => TaskHistory.Output(Json("""{"task_id":"other","outputs":[]}"""), "t", 0));
Reject(() => TaskHistory.Output(Json("""{"outputs":[{"cursor":3,"output":"gap"}]}"""), "t", 0));
Reject(() => TaskHistory.Messages(Json("""{"messages":[{"parts":[{"sessionID":"other"}]}]}"""), "s", "w"));
Reject(() => TaskHistory.Messages(Json("""{"workspace_id":"other","messages":[]}"""), "s", "w"));
Console.WriteLine("Task grid, replay, sub-actions and identity checks passed.");

var catalog = AccountModels.Parse(Json("""
    {"tenant_id":"one","default":"shared/fast","models":["codex/first",
     {"id":"shared/fast","provider":"Shared"},{"id":"shared/fast"},
     {"id":"private/other","tenant_id":"two"}]}
    """), "one");
if (catalog.Options.Count != 2 || catalog.Resolve(null) != "shared/fast" ||
    catalog.Resolve("codex/first") != "codex/first" || catalog.Options.First().Id != "shared/fast")
    throw new Exception("Use the API default across workers and preserve explicit choices.");
Reject(() => AccountModels.Parse(Json("""{"tenant_id":"other","models":[]}"""), "one"));
Reject(() => catalog.Resolve("private/other"));
var missing = AccountModels.Parse(Json("""{"models":["first"],"default":"unavailable"}"""), null);
Reject(() => missing.Resolve(null));
if (missing.Resolve("first") != "first") throw new Exception("Allow explicit choice without a default.");
Console.WriteLine("Account model default, overrides and tenant isolation checks passed.");
await SessionTests.RunAsync();
