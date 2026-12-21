using A2AMonitor.Models;
using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Media;

namespace A2AMonitor;

public sealed partial class TaskDetails : UserControl
{
    public event Action<string>? NewChatRequested;
    private readonly DispatcherTimer _clock = new() { Interval = TimeSpan.FromSeconds(1.25) };
    private readonly List<ReplayEntry> _messages = [], _outputs = [];
    private readonly List<string> _notices = [];
    private List<ReplayEntry> _events = [];
    private AgentTask _task = null!;
    private CancellationTokenSource? _lifetime;
    private CancellationTokenSource? _subscription;
    private TaskActions _actions = null!;
    private bool _outputFailed;
    private CancellationToken _ct;
    private bool _busy, _binding, _verified, _moreHistory, _moreOutput;
    private int _limit = 100;
    private long _cursor;

    public TaskDetails()
    {
        InitializeComponent();
        _clock.Tick += (_, _) =>
        {
            if (Position.Value < Position.Maximum) Position.Value++;
            if (Position.Value >= Position.Maximum) Pause();
        };
    }

    public void Open(AgentTask task, CancellationToken ct)
    {
        _task = task;
        _actions = new TaskActions(task.Id);
        var catalog = App.Controller.Models;
        ReplyModel.ItemsSource = catalog.Options;
        ReplyModel.SelectedItem = catalog.Default;
        _lifetime = CancellationTokenSource.CreateLinkedTokenSource(ct);
        _ct = _lifetime.Token;
        ShowTimeline();
        _ = LoadAsync(false);
    }

    public void CloseDetails()
    {
        Pause();
        _lifetime?.Cancel();
        _subscription?.Dispose();
        _subscription = null;
        _lifetime?.Dispose();
        _lifetime = null;
    }

    private async Task FollowActivityAsync(CancellationToken token)
    {
        if (token.IsCancellationRequested || string.IsNullOrWhiteSpace(_task.EffectiveWorkspaceId)) return;
        var workspace = _task.EffectiveWorkspaceId;
        var project = App.Controller.Workspaces.FirstOrDefault(w => w.Id == workspace)?.Name ?? workspace;
        BusPanel.Visibility = Visibility.Visible;
        void Update(string state, string message)
        {
            if (token.IsCancellationRequested) return;
            BusHeading.Text = $"Project Bus · {state} · {project}";
            BusActivity.Text = message;
        }
        void OnActionReceived(ReplayEntry action)
        {
            if (token.IsCancellationRequested || !_actions.Add(action)) return;
            ActionsTab.Text = _actions.Caption;
            if (Tabs.SelectedItem != ActionsTab) return;
            var follow = Position.Value >= Position.Maximum && !_clock.IsEnabled;
            _events = _actions.Rows;
            _binding = true;
            Position.Maximum = Math.Max(1, _events.Count);
            if (follow) Position.Value = Position.Maximum;
            _binding = false;
            Play.IsEnabled = Position.IsEnabled = _events.Count > 1;
            RenderPosition();
        }
        Update("Connecting…", "");
        try { await App.Client.FollowTaskAsync(_task, Update, OnActionReceived, token); }
        catch (Exception ex) when (ex is OperationCanceledException or HttpRequestException or IOException or InvalidOperationException or UnauthorizedAccessException) { }
        finally
        {
            Update("Offline", "Activity unavailable. Refresh to reconnect.");
        }
    }

    private static Visibility Visible(bool value) => value ? Visibility.Visible : Visibility.Collapsed;
    private bool CanWrite => App.Auth.IsAuthenticated && !App.Auth.IsGuestMode;
    private bool HasSession => !string.IsNullOrWhiteSpace(_task.EffectiveSessionId);
    private bool CanChat => CanWrite && HasSession && !string.IsNullOrWhiteSpace(_task.EffectiveWorkspaceId);

    private void Busy(bool busy)
    {
        _busy = busy;
        Loading.Visibility = Visible(busy);
        Refresh.IsEnabled = !busy;
        Requeue.IsEnabled = Cancel.IsEnabled = LoadMore.IsEnabled = !busy && _verified;
        ReplyModel.IsEnabled = Send.IsEnabled = Draft.IsEnabled = !busy && CanWrite && _verified;
    }

    private void Report(string text)
    {
        Feedback.Text = text;
        Feedback.Visibility = Visible(text.Length != 0);
    }

    private async void OnRefresh(object sender, RoutedEventArgs args) => await LoadAsync(false);
    private async void OnLoadMore(object sender, RoutedEventArgs args) => await LoadAsync(true);

    private async Task LoadAsync(bool more)
    {
        if (_busy || _ct.IsCancellationRequested) return;
        Busy(true);
        Pause();
        Report("");
        _notices.Clear();
        try
        {
            if (!more)
            {
                _subscription?.Cancel();
                _subscription?.Dispose();
                _subscription = CancellationTokenSource.CreateLinkedTokenSource(_ct);
                _actions = new TaskActions(_task.Id);
                _outputFailed = false;
                ActionsTab.Text = "Sub-actions";
                _verified = false;
                var current = await App.Client.FetchTaskAsync(_task.Id, _ct);
                _ct.ThrowIfCancellationRequested();
                if (!string.IsNullOrWhiteSpace(_task.EffectiveWorkspaceId) &&
                    !string.IsNullOrWhiteSpace(current.EffectiveWorkspaceId) &&
                    current.EffectiveWorkspaceId != _task.EffectiveWorkspaceId)
                    throw new InvalidDataException("Task workspace changed. Refresh the grid.");
                if (string.IsNullOrWhiteSpace(current.EffectiveWorkspaceId)) current.WorkspaceId = _task.EffectiveWorkspaceId;
                if (string.IsNullOrWhiteSpace(current.EffectiveSessionId)) current.DirectSessionId = _task.EffectiveSessionId;
                current.WorkerId ??= _task.WorkerId;
                current.AgentName ??= _task.AgentName;
                current.Model ??= _task.Model;
                _task = current;
                _verified = true;
                _ = FollowActivityAsync(_subscription.Token);
                foreach (var entry in TaskHistory.Result(_task.Result))
                    _actions.Add(entry with { TaskId = entry.TaskId ?? _task.Id });
                _cursor = 0;
                _limit = 100;
                _outputs.Clear();
                _messages.Clear();
                _moreOutput = true;
                _moreHistory = HasSession;
            }
            else if (_moreHistory) _limit = Math.Min(_limit * 2, 4096);

            if (_moreHistory)
            {
                try
                {
                    var history = await App.Client.ReadHistoryAsync(_task, _limit, _ct);
                    _messages.Clear();
                    _messages.AddRange(history.Entries);
                    foreach (var entry in history.Entries) _actions.Add(entry);
                    _moreHistory = history.More && _limit < 4096;
                    if (history.More && !_moreHistory) _notices.Add("Showing the latest 4,096 messages.");
                }
                catch (Exception ex) when (!_ct.IsCancellationRequested)
                {
                    _moreHistory = false;
                    _notices.Add("Session history unavailable. " + ex.Message);
                }
            }
            if (_moreOutput)
            {
                try
                {
                    var output = await App.Client.ReadOutputAsync(_task, _cursor, _ct);
                    _ct.ThrowIfCancellationRequested();
                    _outputs.AddRange(output.Events);
                    _actions.Page(output);
                    _cursor = output.Next;
                    _moreOutput = output.More;
                }
                catch (Exception ex) when (!_ct.IsCancellationRequested)
                {
                    _moreOutput = false;
                    _outputFailed = true;
                    _notices.Add("Task output unavailable. " + ex.Message);
                }
            }
            if (!_ct.IsCancellationRequested) ShowTimeline();
        }
        catch (Exception ex)
        {
            if (_ct.IsCancellationRequested) return;
            Report("Could not load details. " + ex.Message);
        }
        finally { if (!_ct.IsCancellationRequested) Busy(false); }
    }

    private void OnTab(SelectorBar sender, SelectorBarSelectionChangedEventArgs args)
    {
        if (_lifetime != null) ShowTimeline();
    }

    private void ShowTimeline()
    {
        Pause();
        var chat = Tabs.SelectedItem == ChatTab;
        var actions = Tabs.SelectedItem == ActionsTab;
        var notices = new List<string>(_notices);
        Heading.Text = _task.EffectivePrompt;
        Identity.Text = $"{new TaskRow(_task).Status}   ·   Task {_task.Id}   ·   Session {_task.EffectiveSessionId ?? "not recorded"}";
        if (_task.Error?.Contains("OpenAI Codex ChatGPT backend is disabled", StringComparison.OrdinalIgnoreCase) == true)
        {
            var row = new TaskRow(_task);
            notices.Add($"Codex disabled on worker · {row.Agent} · requested {_task.Model ?? _task.MetadataString("model_ref") ?? "unknown"} · resolved {_task.MetadataString("model_used") ?? "unknown"}. Choose another configured model or contact the worker owner.");
        }
        if (!HasSession && !actions) notices.Add("No linked session. Showing the task record.");
        if (chat && !CanChat) notices.Add(CanWrite ? "No resumable workspace session. New chat lets you choose an agent and workspace." : "Sign in to send a message.");
        var status = _task.Status.ToLowerInvariant();
        Requeue.Visibility = Visible(CanWrite && status is "failed" or "cancelled" or "canceled" or "timed_out" or "interrupted");
        Cancel.Visibility = Visible(CanWrite && _task.IsRunning);
        Composer.Visibility = Visible(chat && CanWrite);
        ReplyModel.Visibility = Visible(CanChat);
        Send.Content = CanChat ? "Send" : "New chat";
        Draft.PlaceholderText = CanChat ? "Message this session…" : "First message for a new chat…";
        Playback.Visibility = Visible(!chat);
        LoadMore.Visibility = Visible(_moreHistory || _moreOutput && !chat);
        Notice.Text = string.Join(" ", notices);
        Notice.Visibility = Visible(notices.Count > 0);
        var transcript = new List<ReplayEntry>(_messages);
        var hasHistory = transcript.Count > 0;
        if (!hasHistory && !string.IsNullOrWhiteSpace(_task.EffectivePrompt))
            transcript.Add(new("You", _task.EffectivePrompt));
        if (!chat) transcript.AddRange(_outputs);
        if (!chat || !hasHistory) TaskHistory.AppendOutcome(transcript, _task);
        _events = actions ? _actions.Rows
            : chat ? transcript.Where(entry => !entry.IsAction).ToList() : transcript;
        ActionsTab.Text = _actions.Caption;
        Empty.Text = !actions ? "No messages recorded." :
            !_verified ? "Waiting for task details…" :
            _outputFailed ? "Action history unavailable. Refresh to retry." :
            _moreOutput ? "No actions on this page. Load more to continue." :
            _actions.Complete ? "No recorded actions for this task." :
            "No task-specific actions received. The server did not provide a total.";
        _binding = true;
        Position.Maximum = Math.Max(1, _events.Count);
        Position.Value = Position.Maximum;
        _binding = false;
        Play.IsEnabled = Position.IsEnabled = _events.Count > 1;
        RenderPosition();
    }

    private void RenderPosition()
    {
        int count = Math.Min((int)Position.Value, _events.Count);
        Progress.Text = $"{count} / {_events.Count}";
        Empty.Visibility = Visible(count == 0);
        Timeline.ItemsSource = _events.Take(count).ToList();
        if (count > 0) Timeline.ScrollIntoView(_events[count - 1], ScrollIntoViewAlignment.Default);
    }

    private void OnEntryLoaded(object sender, RoutedEventArgs args)
    {
        if (sender is not Border { DataContext: ReplayEntry entry } bubble) return;
        bubble.HorizontalAlignment = entry.IsUser ? HorizontalAlignment.Right : HorizontalAlignment.Stretch;
        bubble.MaxWidth = entry.IsUser ? 510 : double.PositiveInfinity;
        bubble.Background = new SolidColorBrush(entry.IsUser ? ColorHelper.FromArgb(255, 26, 63, 90)
            : entry.IsAction ? ColorHelper.FromArgb(255, 41, 33, 56) : ColorHelper.FromArgb(255, 28, 28, 39));
    }

    private void OnSeek(object sender, RangeBaseValueChangedEventArgs args)
    {
        if (_lifetime != null && !_binding) RenderPosition();
    }

    private void OnPlay(object sender, RoutedEventArgs args)
    {
        if (_clock.IsEnabled) { Pause(); return; }
        if (Position.Value >= Position.Maximum) Position.Value = 1;
        Play.Content = "Pause";
        _clock.Start();
    }

    private void Pause()
    {
        _clock.Stop();
        Play.Content = "Play";
    }

    private void OnLatest(object sender, RoutedEventArgs args)
    {
        Pause();
        Position.Value = Position.Maximum;
    }

    private async void OnAction(object sender, RoutedEventArgs args)
    {
        if (_busy || !_verified || !CanWrite) return;
        bool cancel = sender == Cancel;
        var confirm = new ContentDialog
        {
            XamlRoot = XamlRoot,
            Title = cancel ? "Cancel this task?" : "Requeue this task?",
            Content = $"{_task.Title}\n{_task.Id}\n\n" + (cancel ? "This requests cancellation." : "A worker may execute the task again."),
            PrimaryButtonText = cancel ? "Cancel task" : "Requeue",
            CloseButtonText = "Go back",
            DefaultButton = ContentDialogButton.Close
        };
        Busy(true);
        try
        {
            if (await confirm.ShowAsync() != ContentDialogResult.Primary || _ct.IsCancellationRequested) return;
            if (cancel) await App.Client.CancelTaskAsync(_task.Id, _ct);
            else await App.Client.RequeueAsync(_task.Id, _ct);
            await App.Controller.RefreshAllAsync(_ct);
        }
        catch (Exception ex)
        {
            if (!_ct.IsCancellationRequested) Report("Action not confirmed. Refresh before retrying. " + ex.Message);
        }
        finally { if (!_ct.IsCancellationRequested) Busy(false); }
    }

    private async void OnSend(object sender, RoutedEventArgs args)
    {
        var prompt = Draft.Text.Trim();
        if (_busy || !_verified || !CanWrite || prompt.Length == 0) return;
        if (!CanChat)
        {
            NewChatRequested?.Invoke(prompt);
            return;
        }
        Pause();
        Busy(true);
        Report("Sending…");
        string? queued = null;
        try
        {
            var transcript = _events;
            if (ReplyModel.SelectedItem is not WorkerModelOption selected)
            {
                Report("Choose an account model or refresh the model list.");
                return;
            }
            var model = App.Controller.Models.Resolve(selected.Id);
            var sent = await App.Client.ResumeAsync(_task, prompt, model, _ct);
            _ct.ThrowIfCancellationRequested();
            queued = sent.TaskId;
            if (_messages.Count == 0) _messages.AddRange(transcript);
            _messages.Add(new("You", prompt));
            Draft.Text = "";
            ShowTimeline();
            if (queued == null)
            {
                _messages.Add(new("Agent", sent.Reply!));
                Report("");
                ShowTimeline();
                return;
            }
            Report($"Queued · {queued}");
            for (var attempt = 0; attempt < 100; attempt++)
            {
                await Task.Delay(3000, _ct);
                var task = await App.Client.FetchTaskAsync(queued, _ct);
                _ct.ThrowIfCancellationRequested();
                if (task.IsRunning) { Report($"{task.Status} · {queued}"); continue; }
                _messages.Add(new("Agent", task.Error ?? task.Result ?? $"Task {task.Status}. Refresh for session history."));
                Report($"{task.Status} · {queued}");
                ShowTimeline();
                return;
            }
            Report($"Still waiting for {queued}. Refresh to check history.");
        }
        catch (OperationCanceledException) when (_ct.IsCancellationRequested) { }
        catch (Exception ex)
        {
            Report((queued == null ? "Send not confirmed. Check history before resending. " : $"Check task {queued}. ") + ex.Message);
        }
        finally { if (!_ct.IsCancellationRequested) Busy(false); }
    }
}
