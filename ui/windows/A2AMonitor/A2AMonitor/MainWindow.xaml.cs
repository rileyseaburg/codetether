using A2AMonitor.Models;
using A2AMonitor.Services;
using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Data;
using Microsoft.UI.Xaml.Media;
using Windows.ApplicationModel.DataTransfer;
using Windows.Security.Credentials.UI;

namespace A2AMonitor;

public sealed partial class MainWindow : Window
{
    private WorkSession? _selectedSession;
    private CancellationTokenSource? _backgroundCts;
    private bool _updatingModelPicker;
    private ToggleButton? _openFleetRow;

    public MainWindow()
    {
        InitializeComponent();
        ExtendsContentIntoTitleBar = false;
        Title = "A2A Monitor";
        var iconPath = Path.Combine(AppContext.BaseDirectory, "Assets", "AppIcon.ico");
        if (File.Exists(iconPath))
            AppWindow.SetIcon(iconPath);

        SessionsListView.ItemsSource = App.Controller.Sessions;
        App.Controller.PropertyChanged += OnTaskRefresh;
        App.Auth.SessionExpired += OnSessionExpired;
        Closed += (_, _) =>
        {
            App.Auth.SessionExpired -= OnSessionExpired;
            App.Controller.PropertyChanged -= OnTaskRefresh;
            _backgroundCts?.Cancel();
            CloseTaskDetails();
        };
        ActivityListView.ItemsSource = App.Controller.ActivityMessages;
        FleetListView.ItemsSource = App.Controller.Workers;

        _ = InitializeAsync();
    }

    private async Task InitializeAsync()
    {
        await App.Auth.RestoreSessionAsync();
        ServerUrlBox.Text = App.Auth.BaseUrl;
        UpdateAuthVisualState();
        if (App.Auth.IsAuthenticated)
            StartRealtimeSync();
    }

    private void UpdateAuthVisualState()
    {
        var signedIn = App.Auth.IsAuthenticated;
        LoginOverlay.Visibility = signedIn ? Visibility.Collapsed : Visibility.Visible;
        MainNav.Visibility = signedIn ? Visibility.Visible : Visibility.Collapsed;
        UnlockButton.Visibility = !signedIn && App.Auth.HelloRequired ? Visibility.Visible : Visibility.Collapsed;
        HelloButton.Visibility = signedIn && !App.Auth.IsGuestMode && OperatingSystem.IsWindowsVersionAtLeast(10, 0, 22000)
            ? Visibility.Visible : Visibility.Collapsed;
        HelloButton.Content = App.Auth.HelloRequired ? "Disable Windows Hello" : "Enable Windows Hello";
        SignOutButton.Content = App.Auth.IsGuestMode ? "Sign in" : "Sign Out";

        if (signedIn)
        {
            PasswordBox.Password = "";
            LoginNotice.Visibility = Visibility.Collapsed;
            UserIdentityText.Text = App.Auth.IsGuestMode
                ? "Guest Mode"
                : (App.Auth.CurrentUser?.DisplayName ?? "Signed In");
            MainNav.SelectedItem = MainNav.MenuItems.FirstOrDefault();
        }
    }

    private void StartRealtimeSync()
    {
        _backgroundCts?.Cancel();
        _backgroundCts = new CancellationTokenSource();
        var ct = _backgroundCts.Token;

        _ = Task.Run(async () =>
        {
            // Initial refresh
            DispatcherQueue.TryEnqueue(async () =>
            {
                if (ct.IsCancellationRequested) return;
                await App.Controller.RefreshAllAsync(ct);
                if (ct.IsCancellationRequested) return;
                SyncErrorBanner();
                RenderSelectedSession();
            });

            // Live SSE stream for instant activity updates
            _ = App.Client.StreamMonitorEventsAsync(
                msg => DispatcherQueue.TryEnqueue(() =>
                {
                    if (ct.IsCancellationRequested) return;
                    App.Controller.ActivityMessages.Insert(0, msg);
                    while (App.Controller.ActivityMessages.Count > 500)
                        App.Controller.ActivityMessages.RemoveAt(App.Controller.ActivityMessages.Count - 1);
                }),
                connected => DispatcherQueue.TryEnqueue(() =>
                {
                    if (ct.IsCancellationRequested) return;
                    App.Controller.IsStreamConnected = connected;
                    ConnectionBadgeText.Text = connected ? "● Live SSE Connected" : "○ Reconnecting…";
                }),
                ct);

            // Periodic poll for running work sessions + cross-client task sync
            while (!ct.IsCancellationRequested)
            {
                try
                {
                    await Task.Delay(TimeSpan.FromSeconds(3), ct);
                    DispatcherQueue.TryEnqueue(async () =>
                    {
                        if (!ct.IsCancellationRequested && _selectedSession is { IsRunning: true })
                        {
                            try
                            {
                                await App.Controller.PollSessionAsync(_selectedSession, ct);
                                RenderSelectedSession();
                            }
                            catch { /* Transient poll retry */ }
                        }
                    });
                }
                catch (OperationCanceledException) { break; }
            }
        }, ct);
    }

    // MARK: - Auth Handlers

    private static void CopyTextToClipboard(string text)
    {
        var dp = new DataPackage();
        dp.SetText(text);
        Clipboard.SetContent(dp);
        Clipboard.Flush();
    }

    private void ShowLoginError(string message)
    {
        LoginErrorText.Text = message;
        LoginErrorHint.Text = "Click to copy error details";
        LoginErrorButton.Visibility = Visibility.Visible;
    }

    private void HideLoginError()
    {
        LoginErrorButton.Visibility = Visibility.Collapsed;
    }

    private void OnCopyLoginErrorClick(object sender, RoutedEventArgs e)
    {
        var payload = $"A2A Monitor Login Error\nServer: {App.Auth.BaseUrl}\nTime: {DateTimeOffset.UtcNow:O}\nError: {LoginErrorText.Text}";
        CopyTextToClipboard(payload);
        LoginErrorHint.Text = "Copied to clipboard!";
    }

    private void OnCopyBannerErrorClick(object sender, RoutedEventArgs e)
    {
        var payload = $"A2A Monitor API Error\nServer: {App.Auth.BaseUrl}\nTime: {DateTimeOffset.UtcNow:O}\nError: {AppErrorBanner.Message}";
        CopyTextToClipboard(payload);
        CopyBannerErrorButton.Content = "Copied!";
    }

    private void SyncErrorBanner()
    {
        if (!App.Auth.IsAuthenticated) { AppErrorBanner.IsOpen = false; return; }
        if (!string.IsNullOrWhiteSpace(App.Controller.ErrorMessage))
        {
            AppErrorBanner.Message = $"{App.Controller.ErrorMessage} (Server: {App.Auth.BaseUrl})";
            CopyBannerErrorButton.Content = "Copy Error";
            AppErrorBanner.IsOpen = true;
        }
        else
        {
            AppErrorBanner.IsOpen = false;
        }
    }

    private async void OnWebSignInClick(object sender, RoutedEventArgs e)
    {
        HideLoginError();
        LoginOverlay.IsEnabled = false;
        try
        {
            await App.Auth.SignInWithCodeTetherWebAsync("https://codetether.run");
            ServerUrlBox.Text = App.Auth.BaseUrl;
            UpdateAuthVisualState();
            StartRealtimeSync();
        }
        catch (Exception ex)
        {
            ShowLoginError(ex.Message);
        }
        finally
        {
            LoginOverlay.IsEnabled = true;
        }
    }

    private async void OnKeycloakSignInClick(object sender, RoutedEventArgs e)
    {
        HideLoginError();
        App.Auth.BaseUrl = ServerUrlBox.Text;
        LoginOverlay.IsEnabled = false;
        try
        {
            await App.Auth.SignInWithKeycloakAsync();
            UpdateAuthVisualState();
            StartRealtimeSync();
        }
        catch (Exception ex)
        {
            ShowLoginError(ex.Message);
        }
        finally
        {
            LoginOverlay.IsEnabled = true;
        }
    }

    private async void OnPasswordSignInClick(object sender, RoutedEventArgs e)
    {
        HideLoginError();
        App.Auth.BaseUrl = ServerUrlBox.Text;
        LoginOverlay.IsEnabled = false;
        try
        {
            await App.Auth.LoginAsync(EmailBox.Text.Trim(), PasswordBox.Password);
            UpdateAuthVisualState();
            StartRealtimeSync();
        }
        catch (Exception ex)
        {
            ShowLoginError(ex.Message);
        }
        finally
        {
            LoginOverlay.IsEnabled = true;
        }
    }

    private void OnGuestClick(object sender, RoutedEventArgs e)
    {
        App.Auth.BaseUrl = ServerUrlBox.Text;
        App.Auth.EnableGuestMode();
        UpdateAuthVisualState();
        StartRealtimeSync();
    }

    private async Task<bool> VerifyHelloAsync()
    {
        if (!OperatingSystem.IsWindowsVersionAtLeast(10, 0, 22000) ||
            await UserConsentVerifier.CheckAvailabilityAsync() != UserConsentVerifierAvailability.Available)
            throw new InvalidOperationException("Windows Hello is unavailable. Check Windows sign-in options or sign in with CodeTether.");
        var hwnd = WinRT.Interop.WindowNative.GetWindowHandle(this);
        var result = await UserConsentVerifierInterop.RequestVerificationForWindowAsync(hwnd,
            "Verify your identity for A2A Monitor on this PC.");
        if (result == UserConsentVerificationResult.Verified) return true;
        if (result == UserConsentVerificationResult.Canceled) return false;
        throw new InvalidOperationException("Windows Hello could not verify you. Try again or sign in with CodeTether.");
    }

    private async void OnUnlockClick(object sender, RoutedEventArgs args)
    {
        LoginOverlay.IsEnabled = false;
        HideLoginError();
        try
        {
            await App.Auth.RestoreSessionAsync(VerifyHelloAsync);
            if (!App.Auth.IsAuthenticated) return;
            ServerUrlBox.Text = App.Auth.BaseUrl;
            UpdateAuthVisualState();
            StartRealtimeSync();
        }
        catch (Exception ex) { ShowLoginError(ex.Message); }
        finally { LoginOverlay.IsEnabled = true; }
    }

    private async void OnHelloClick(object sender, RoutedEventArgs args)
    {
        HelloButton.IsEnabled = false;
        HelloNotice.Visibility = Visibility.Collapsed;
        try
        {
            var enabled = !App.Auth.HelloRequired;
            await App.Auth.SetHelloAsync(enabled, VerifyHelloAsync);
            if (!App.Auth.IsAuthenticated || App.Auth.HelloRequired != enabled) return;
            HelloButton.Content = enabled ? "Disable Windows Hello" : "Enable Windows Hello";
            HelloNotice.Text = enabled ? "Use Windows Hello to unlock this session next time." : "Automatic session restore is on.";
            HelloNotice.Visibility = Visibility.Visible;
        }
        catch (Exception ex)
        {
            HelloNotice.Text = ex.Message;
            HelloNotice.Visibility = Visibility.Visible;
        }
        finally { HelloButton.IsEnabled = true; }
    }

    private void OnSessionExpired() => DispatcherQueue.TryEnqueue(() =>
    {
        if (App.Auth.IsAuthenticated) return;
        ResetSessionView();
        UpdateAuthVisualState();
        LoginNotice.Text = "Your session expired. Sign in again to reconnect.";
        LoginNotice.Visibility = Visibility.Visible;
        KeycloakSignInButton.Focus(FocusState.Programmatic);
    });

    private void ResetSessionView()
    {
        _backgroundCts?.Cancel();
        ResetTasks();
        App.Controller.ResetSession();
        AppErrorBanner.IsOpen = false;
        AppErrorBanner.Message = "";
        HelloNotice.Visibility = LoginNotice.Visibility = Visibility.Collapsed;
        HideLoginError();
        ChatMessagesPanel.Children.Clear();
        ChatModelPicker.ItemsSource = null;
        ChatComposerBox.Text = string.Empty;
        _selectedSession = null;
    }

    private async void OnSignOutClick(object sender, RoutedEventArgs e)
    {
        ResetSessionView();
        await App.Auth.LogoutAsync();
        UpdateAuthVisualState();
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e)
    {
        await App.Controller.RefreshAllAsync();
        SyncErrorBanner();
        RenderSelectedSession();
    }

    // MARK: - Navigation

    private void OnNavSelectionChanged(NavigationView sender, NavigationViewSelectionChangedEventArgs args)
    {
        var tag = (args.SelectedItem as NavigationViewItem)?.Tag?.ToString() ?? "agents";
        AgentsPanel.Visibility = tag == "agents" ? Visibility.Visible : Visibility.Collapsed;
        TasksPanel.Visibility = tag == "tasks" ? Visibility.Visible : Visibility.Collapsed;
        if (tag != "tasks") CloseTaskDetails();
        ActivityPanel.Visibility = tag == "activity" ? Visibility.Visible : Visibility.Collapsed;
        FleetPanel.Visibility = tag == "fleet" ? Visibility.Visible : Visibility.Collapsed;
    }

    // MARK: - Fleet grid (mirrors the Tasks row pattern from TaskGrid.tsx)

    private void OnFleetViewportChanged(object sender, SizeChangedEventArgs e) => FleetTable.Width = Math.Max(700, e.NewSize.Width);

    /// <summary>Single-open accordion: each detail row's visibility follows its toggle's IsChecked.</summary>
    private void OnFleetExpand(object sender, RoutedEventArgs e)
    {
        var button = (ToggleButton)sender;
        if (button.IsChecked == true)
        {
            if (_openFleetRow is { } previous && !ReferenceEquals(previous, button))
            {
                previous.IsChecked = false;
                SetChevron(previous, "\uE76C");
            }
            _openFleetRow = button;
            SetChevron(button, "\uE70D");
            button.StartBringIntoView(new BringIntoViewOptions { VerticalAlignmentRatio = 0.0 });
        }
        else
        {
            SetChevron(button, "\uE76C");
            if (ReferenceEquals(_openFleetRow, button)) _openFleetRow = null;
        }
    }

    /// <summary>Row templates root at a StackPanel that owns their namescope, so the chevron is looked up there.</summary>
    private static void SetChevron(ToggleButton row, string glyph)
    {
        if (row.Parent is StackPanel host && host.FindName("Chevron") is FontIcon chevron)
            chevron.Glyph = glyph;
    }

    /// <summary>Keeps the fleet header count and empty state in step with the worker collection after a refresh.</summary>
    private void UpdateFleetSummary()
    {
        var count = App.Controller.Workers.Count;
        FleetCount.Text = count == 0 ? "" : $"{count} {(count == 1 ? "agent" : "agents")}";
        FleetEmpty.Text = App.Controller.ErrorMessage == null
            ? "No agents connected. Refresh once a worker registers."
            : "Fleet unavailable. Refresh to retry.";
        FleetEmpty.Visibility = count == 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    // MARK: - Work Sessions

    private void OnSessionSelected(object sender, SelectionChangedEventArgs e)
    {
        _selectedSession = SessionsListView.SelectedItem as WorkSession;
        RenderSelectedSession();
    }

    private void OnNewSessionClick(object sender, RoutedEventArgs e) => StartNewChat("");

    private async void StartNewChat(string draft)
    {
        if (draft.Length == 0) await App.Controller.RefreshAllAsync();
        if (!App.Auth.IsAuthenticated) return;
        var workers = App.Controller.OnlineSessionWorkers;
        if (workers.Count == 0)
        {
            var alert = new ContentDialog
            {
                Title = "No Online Agents",
                Content = "No session-capable agents are currently online. Refresh once a worker connects.",
                CloseButtonText = "OK",
                XamlRoot = Content.XamlRoot
            };
            await alert.ShowAsync();
            return;
        }

        var workerCombo = new ComboBox { Header = "Agent", HorizontalAlignment = HorizontalAlignment.Stretch, ItemsSource = workers, DisplayMemberPath = nameof(AgentWorker.DisplayName), SelectedIndex = 0 };
        var projectCombo = new ComboBox { Header = "Project", HorizontalAlignment = HorizontalAlignment.Stretch, DisplayMemberPath = nameof(Codebase.Name) };
        var modelSearch = new TextBox { Header = "Filter Models", PlaceholderText = "Search provider or model…" };
        var catalog = App.Controller.Models;
        var modelCombo = new ComboBox { Header = "Account model", HorizontalAlignment = HorizontalAlignment.Stretch,
            PlaceholderText = catalog.Options.Count == 0 ? "No models available · refresh to retry" : "Choose a model",
            DisplayMemberPath = nameof(WorkerModelOption.Display) };
        var promptBox = new TextBox { Header = "First message", Text = draft, PlaceholderText = "Describe what you want the agent to do…", AcceptsReturn = true, TextWrapping = TextWrapping.Wrap, Height = 120 };

        void SyncWorkerOptions()
        {
            if (workerCombo.SelectedItem is not AgentWorker w) return;
            var projects = App.Controller.ProjectsFor(w);
            projectCombo.ItemsSource = projects;
            projectCombo.SelectedIndex = projects.Count > 0 ? 0 : -1;
        }

        void FilterModels()
        {
            var selected = modelCombo.SelectedItem as WorkerModelOption;
            var q = modelSearch.Text.Trim();
            var filtered = catalog.Options
                .Where(m => string.IsNullOrEmpty(q) || m.Id.Contains(q, StringComparison.OrdinalIgnoreCase) || m.ProviderName.Contains(q, StringComparison.OrdinalIgnoreCase))
                .ToList();
            modelCombo.ItemsSource = filtered;
            modelCombo.SelectedItem = filtered.FirstOrDefault(m => m.Id == selected?.Id)
                ?? filtered.FirstOrDefault(m => m.IsDefault);
        }

        workerCombo.SelectionChanged += (_, _) => SyncWorkerOptions();
        modelSearch.TextChanged += (_, _) => FilterModels();
        SyncWorkerOptions();
        FilterModels();

        var panel = new StackPanel { Spacing = 10, MinWidth = 420 };
        panel.Children.Add(workerCombo);
        panel.Children.Add(projectCombo);
        panel.Children.Add(modelSearch);
        panel.Children.Add(modelCombo);
        panel.Children.Add(promptBox);

        var dialog = new ContentDialog
        {
            Title = "New Work Session",
            Content = panel,
            PrimaryButtonText = "Start Session",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };

        void Validate() => dialog.IsPrimaryButtonEnabled = projectCombo.SelectedItem != null &&
            modelCombo.SelectedItem != null && !string.IsNullOrWhiteSpace(promptBox.Text);
        projectCombo.SelectionChanged += (_, _) => Validate();
        modelCombo.SelectionChanged += (_, _) => Validate();
        promptBox.TextChanged += (_, _) => Validate();
        Validate();
        if (await dialog.ShowAsync() == ContentDialogResult.Primary && App.Auth.IsAuthenticated &&
            workerCombo.SelectedItem is AgentWorker selectedWorker &&
            projectCombo.SelectedItem is Codebase selectedProject &&
            modelCombo.SelectedItem is WorkerModelOption selectedModel)
        {
            try
            {
                var session = await App.Controller.StartSessionAsync(selectedWorker, selectedProject, promptBox.Text, selectedModel);
                MainNav.SelectedItem = MainNav.MenuItems.OfType<NavigationViewItem>().First(item => (string)item.Tag == "agents");
                SessionsListView.SelectedItem = session;
                _selectedSession = session;
                RenderSelectedSession();
            }
            catch (Exception ex)
            {
                if (!App.Auth.IsAuthenticated) return;
                var err = new ContentDialog { Title = "Could not start session", Content = ex.Message, CloseButtonText = "OK", XamlRoot = Content.XamlRoot };
                await err.ShowAsync();
            }
        }
    }

    private void OnChatModelChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_updatingModelPicker || _selectedSession is null) return;
        if (ChatModelPicker.SelectedItem is WorkerModelOption option)
        {
            App.Controller.SelectModel(_selectedSession, option);
        }
    }

    private async void OnSendOrSteerClick(object sender, RoutedEventArgs e)
    {
        if (_selectedSession is null) return;
        var text = ChatComposerBox.Text.Trim();
        if (string.IsNullOrEmpty(text)) return;

        ChatSendButton.IsEnabled = false;
        try
        {
            if (_selectedSession.IsRunning)
                await App.Controller.SteerAsync(_selectedSession, text);
            else
                await App.Controller.SendTurnAsync(_selectedSession, text);

            ChatComposerBox.Text = string.Empty;
            RenderSelectedSession();
        }
        catch (Exception ex)
        {
            if (!App.Auth.IsAuthenticated) return;
            var err = new ContentDialog { Title = "Send failed", Content = ex.Message, CloseButtonText = "OK", XamlRoot = Content.XamlRoot };
            await err.ShowAsync();
        }
        finally
        {
            ChatSendButton.IsEnabled = true;
        }
    }

    private async void OnStopTurnClick(object sender, RoutedEventArgs e)
    {
        if (_selectedSession is null) return;
        try
        {
            await App.Controller.StopSessionAsync(_selectedSession);
            RenderSelectedSession();
        }
        catch { /* Ignored */ }
    }

    private void RenderSelectedSession()
    {
        ChatMessagesPanel.Children.Clear();
        if (_selectedSession is null)
        {
            ChatWorkerTitle.Text = "Select or start a Work Session";
            ChatWorkspacePath.Text = string.Empty;
            StopTurnButton.Visibility = Visibility.Collapsed;
            return;
        }

        ChatWorkerTitle.Text = _selectedSession.WorkerName;
        ChatWorkspacePath.Text = _selectedSession.WorkspacePath;
        StopTurnButton.Visibility = _selectedSession.IsRunning ? Visibility.Visible : Visibility.Collapsed;
        ChatComposerBox.PlaceholderText = _selectedSession.IsRunning ? "Steer this agent live…" : "Message this agent…";
        ChatSendButton.Content = _selectedSession.IsRunning ? "Steer" : "Send";

        _updatingModelPicker = true;
        var models = App.Controller.Models;
        ChatModelPicker.ItemsSource = models.Options;
        ChatModelPicker.DisplayMemberPath = nameof(WorkerModelOption.Display);
        ChatModelPicker.SelectedItem = _selectedSession.ModelOverride == null ? models.Default
            : models.Options.FirstOrDefault(m => m.Id == _selectedSession.ModelOverride);
        _updatingModelPicker = false;

        foreach (var turn in _selectedSession.Turns)
        {
            // User bubble
            var userBubble = new Border
            {
                HorizontalAlignment = HorizontalAlignment.Right,
                Background = new SolidColorBrush(ColorHelper.FromArgb(255, 37, 99, 235)),
                CornerRadius = new CornerRadius(16),
                Padding = new Thickness(14, 10, 14, 10),
                MaxWidth = 640,
                Child = new TextBlock { Text = turn.Prompt, TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true }
            };
            ChatMessagesPanel.Children.Add(userBubble);

            // Mid-turn steering badges
            foreach (var steer in turn.Steers)
            {
                var steerBubble = new Border
                {
                    HorizontalAlignment = HorizontalAlignment.Right,
                    Background = new SolidColorBrush(ColorHelper.FromArgb(70, 245, 158, 11)),
                    BorderBrush = new SolidColorBrush(ColorHelper.FromArgb(180, 245, 158, 11)),
                    BorderThickness = new Thickness(1),
                    CornerRadius = new CornerRadius(12),
                    Padding = new Thickness(12, 8, 12, 8),
                    Child = new TextBlock { Text = $"Steer: {steer}", TextWrapping = TextWrapping.Wrap }
                };
                ChatMessagesPanel.Children.Add(steerBubble);
            }

            // Agent response card
            var agentCardStack = new StackPanel { Spacing = 8 };
            agentCardStack.Children.Add(new TextBlock
            {
                Text = $"{_selectedSession.WorkerName} · {turn.Status}",
                FontSize = 12,
                Foreground = new SolidColorBrush(ColorHelper.FromArgb(255, 34, 211, 238))
            });

            if (!string.IsNullOrWhiteSpace(turn.Response))
            {
                agentCardStack.Children.Add(new TextBlock
                {
                    Text = turn.Response,
                    TextWrapping = TextWrapping.Wrap,
                    IsTextSelectionEnabled = true
                });

                // Inline Sandboxed WebView2 preview for HTML/SVG/JS responses
                var artifacts = ArtifactExtractor.Extract(turn.Response);
                foreach (var artifact in artifacts)
                {
                    var webView = new WebView2 { Height = 320, HorizontalAlignment = HorizontalAlignment.Stretch };
                    var html = artifact.HtmlDocument;
                    webView.Loaded += async (_, _) =>
                    {
                        await webView.EnsureCoreWebView2Async();
                        webView.NavigateToString(html);
                    };

                    var previewCard = new Border
                    {
                        BorderBrush = new SolidColorBrush(ColorHelper.FromArgb(60, 255, 255, 255)),
                        BorderThickness = new Thickness(1),
                        CornerRadius = new CornerRadius(12),
                        Padding = new Thickness(8),
                        Child = new StackPanel
                        {
                            Spacing = 6,
                            Children =
                            {
                                new TextBlock { Text = artifact.Title, FontSize = 12, Foreground = new SolidColorBrush(ColorHelper.FromArgb(255, 34, 211, 238)) },
                                webView
                            }
                        }
                    };
                    agentCardStack.Children.Add(previewCard);
                }
            }
            else if (turn.Status is "pending" or "working" or "running")
            {
                agentCardStack.Children.Add(new StackPanel
                {
                    Orientation = Orientation.Horizontal,
                    Spacing = 10,
                    Children =
                    {
                        new ProgressRing { IsActive = true, Width = 18, Height = 18 },
                        new TextBlock { Text = "Agent is working… You can steer or switch models live.", VerticalAlignment = VerticalAlignment.Center }
                    }
                });
            }

            if (!string.IsNullOrWhiteSpace(turn.Error))
            {
                var errText = turn.Error;
                var taskId = turn.TaskId ?? "none";
                var modelId = _selectedSession.Model ?? "none";
                var copyBtn = new Button { Content = "Copy Error" };
                copyBtn.Click += (_, _) =>
                {
                    CopyTextToClipboard($"A2A Monitor Task Error\nServer: {App.Auth.BaseUrl}\nWorker: {_selectedSession.WorkerName}\nModel: {modelId}\nTask: {taskId}\nError: {errText}");
                    copyBtn.Content = "Copied!";
                };
                var retryBtn = new Button { Content = "Retry Turn" };
                retryBtn.Click += async (_, _) =>
                {
                    await App.Controller.RetryLastTurnAsync(_selectedSession);
                    RenderSelectedSession();
                };

                agentCardStack.Children.Add(new TextBlock
                {
                    Text = $"Error: {errText}",
                    Foreground = new SolidColorBrush(ColorHelper.FromArgb(255, 248, 113, 113)),
                    TextWrapping = TextWrapping.Wrap,
                    IsTextSelectionEnabled = true
                });
                agentCardStack.Children.Add(new StackPanel
                {
                    Orientation = Orientation.Horizontal,
                    Spacing = 8,
                    Children = { copyBtn, retryBtn }
                });
            }

            var agentCard = new Border
            {
                Background = new SolidColorBrush(ColorHelper.FromArgb(255, 24, 24, 34)),
                BorderBrush = new SolidColorBrush(ColorHelper.FromArgb(255, 44, 44, 58)),
                BorderThickness = new Thickness(1),
                CornerRadius = new CornerRadius(16),
                Padding = new Thickness(14),
                Child = agentCardStack
            };
            ChatMessagesPanel.Children.Add(agentCard);
        }
    }
}

/// <summary>Pill text colour for a task row status, mirroring TaskGrid.tsx status colours.</summary>
public sealed class TaskStatusBrushConverter : IValueConverter
{
    private static readonly Brush Green = new SolidColorBrush(ColorHelper.FromArgb(255, 94, 226, 172));
    private static readonly Brush Red = new SolidColorBrush(ColorHelper.FromArgb(255, 253, 147, 148));
    private static readonly Brush Amber = new SolidColorBrush(ColorHelper.FromArgb(255, 251, 191, 88));
    private static readonly Brush Cyan = new SolidColorBrush(Colors.Cyan);
    private static readonly Brush Muted = new SolidColorBrush(Colors.LightGray);

    public object Convert(object value, Type targetType, object parameter, string language)
    {
        if (value is not TaskRow row) return Muted;
        return row.Status switch
        {
            "completed" or "succeeded" => Green,
            "error" or "failed" or "timed_out" => Red,
            "pending" or "queued" => Amber,
            _ => row.Task.IsRunning ? Cyan : Muted
        };
    }

    public object ConvertBack(object value, Type targetType, object parameter, string language) => throw new NotSupportedException();
}

/// <summary>Pill text colour for an agent worker status: online green, offline gray, anything else amber.</summary>
public sealed class WorkerStatusBrushConverter : IValueConverter
{
    private static readonly Brush Green = new SolidColorBrush(ColorHelper.FromArgb(255, 94, 226, 172));
    private static readonly Brush Amber = new SolidColorBrush(ColorHelper.FromArgb(255, 251, 191, 88));
    private static readonly Brush Muted = new SolidColorBrush(Colors.LightGray);

    public object Convert(object value, Type targetType, object parameter, string language)
    {
        var status = (value as AgentWorker)?.Status?.ToLowerInvariant();
        return status switch
        {
            "active" or "online" => Green,
            "offline" or null => Muted,
            _ => Amber
        };
    }

    public object ConvertBack(object value, Type targetType, object parameter, string language) => throw new NotSupportedException();
}

/// <summary>Drives the fleet detail row's visibility from its row toggle's IsChecked.</summary>
public sealed class BoolToVisibilityConverter : IValueConverter
{
    public object Convert(object value, Type targetType, object parameter, string language) =>
        value is true ? Visibility.Visible : Visibility.Collapsed;

    public object ConvertBack(object value, Type targetType, object parameter, string language) =>
        value is Visibility.Visible;
}
