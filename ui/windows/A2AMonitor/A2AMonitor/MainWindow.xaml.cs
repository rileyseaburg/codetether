using A2AMonitor.Models;
using A2AMonitor.Services;
using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;

namespace A2AMonitor;

public sealed partial class MainWindow : Window
{
    private WorkSession? _selectedSession;
    private CancellationTokenSource? _backgroundCts;
    private bool _updatingModelPicker;

    public MainWindow()
    {
        InitializeComponent();
        ExtendsContentIntoTitleBar = false;
        Title = "A2A Monitor";
        var iconPath = Path.Combine(AppContext.BaseDirectory, "Assets", "AppIcon.ico");
        if (File.Exists(iconPath))
            AppWindow.SetIcon(iconPath);

        SessionsListView.ItemsSource = App.Controller.Sessions;
        TasksListView.ItemsSource = App.Controller.Tasks;
        ActivityListView.ItemsSource = App.Controller.ActivityMessages;
        FleetListView.ItemsSource = App.Controller.Workers;

        _ = InitializeAsync();
    }

    private async Task InitializeAsync()
    {
        await App.Auth.RestoreSessionAsync();
        UpdateAuthVisualState();
        if (App.Auth.IsAuthenticated)
            StartRealtimeSync();
    }

    private void UpdateAuthVisualState()
    {
        var signedIn = App.Auth.IsAuthenticated;
        LoginOverlay.Visibility = signedIn ? Visibility.Collapsed : Visibility.Visible;
        MainNav.Visibility = signedIn ? Visibility.Visible : Visibility.Collapsed;

        if (signedIn)
        {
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
                await App.Controller.RefreshAllAsync(ct);
                RenderSelectedSession();
            });

            // Live SSE stream for instant activity updates
            _ = App.Client.StreamMonitorEventsAsync(
                msg => DispatcherQueue.TryEnqueue(() =>
                {
                    App.Controller.ActivityMessages.Insert(0, msg);
                    while (App.Controller.ActivityMessages.Count > 500)
                        App.Controller.ActivityMessages.RemoveAt(App.Controller.ActivityMessages.Count - 1);
                }),
                connected => DispatcherQueue.TryEnqueue(() =>
                {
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
                        if (_selectedSession is { IsRunning: true })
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

    private async void OnKeycloakSignInClick(object sender, RoutedEventArgs e)
    {
        LoginErrorText.Visibility = Visibility.Collapsed;
        App.Auth.BaseUrl = ServerUrlBox.Text;
        KeycloakSignInButton.IsEnabled = false;
        try
        {
            await App.Auth.SignInWithKeycloakAsync();
            UpdateAuthVisualState();
            StartRealtimeSync();
        }
        catch (Exception ex)
        {
            LoginErrorText.Text = ex.Message;
            LoginErrorText.Visibility = Visibility.Visible;
        }
        finally
        {
            KeycloakSignInButton.IsEnabled = true;
        }
    }

    private async void OnPasswordSignInClick(object sender, RoutedEventArgs e)
    {
        LoginErrorText.Visibility = Visibility.Collapsed;
        App.Auth.BaseUrl = ServerUrlBox.Text;
        PasswordSignInButton.IsEnabled = false;
        try
        {
            await App.Auth.LoginAsync(EmailBox.Text.Trim(), PasswordBox.Password);
            UpdateAuthVisualState();
            StartRealtimeSync();
        }
        catch (Exception ex)
        {
            LoginErrorText.Text = ex.Message;
            LoginErrorText.Visibility = Visibility.Visible;
        }
        finally
        {
            PasswordSignInButton.IsEnabled = true;
        }
    }

    private void OnGuestClick(object sender, RoutedEventArgs e)
    {
        App.Auth.BaseUrl = ServerUrlBox.Text;
        App.Auth.EnableGuestMode();
        UpdateAuthVisualState();
        StartRealtimeSync();
    }

    private async void OnSignOutClick(object sender, RoutedEventArgs e)
    {
        _backgroundCts?.Cancel();
        _selectedSession = null;
        await App.Auth.LogoutAsync();
        UpdateAuthVisualState();
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e)
    {
        await App.Controller.RefreshAllAsync();
        RenderSelectedSession();
    }

    // MARK: - Navigation

    private void OnNavSelectionChanged(NavigationView sender, NavigationViewSelectionChangedEventArgs args)
    {
        var tag = (args.SelectedItem as NavigationViewItem)?.Tag?.ToString() ?? "agents";
        AgentsPanel.Visibility = tag == "agents" ? Visibility.Visible : Visibility.Collapsed;
        TasksPanel.Visibility = tag == "tasks" ? Visibility.Visible : Visibility.Collapsed;
        ActivityPanel.Visibility = tag == "activity" ? Visibility.Visible : Visibility.Collapsed;
        FleetPanel.Visibility = tag == "fleet" ? Visibility.Visible : Visibility.Collapsed;
    }

    // MARK: - Work Sessions

    private void OnSessionSelected(object sender, SelectionChangedEventArgs e)
    {
        _selectedSession = SessionsListView.SelectedItem as WorkSession;
        RenderSelectedSession();
    }

    private async void OnNewSessionClick(object sender, RoutedEventArgs e)
    {
        await App.Controller.RefreshAllAsync();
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
        var modelCombo = new ComboBox { Header = "Model", HorizontalAlignment = HorizontalAlignment.Stretch, DisplayMemberPath = nameof(WorkerModelOption.Id) };
        var promptBox = new TextBox { Header = "Task Prompt", PlaceholderText = "Describe what you want the agent to do…", AcceptsReturn = true, TextWrapping = TextWrapping.Wrap, Height = 120 };

        void SyncWorkerOptions()
        {
            if (workerCombo.SelectedItem is not AgentWorker w) return;
            var projects = App.Controller.ProjectsFor(w);
            projectCombo.ItemsSource = projects;
            projectCombo.SelectedIndex = projects.Count > 0 ? 0 : -1;

            var q = modelSearch.Text.Trim();
            var filtered = w.ModelOptions
                .Where(m => string.IsNullOrEmpty(q) || m.Id.Contains(q, StringComparison.OrdinalIgnoreCase) || m.ProviderName.Contains(q, StringComparison.OrdinalIgnoreCase))
                .ToList();
            modelCombo.ItemsSource = filtered;
            modelCombo.SelectedIndex = filtered.Count > 0 ? 0 : -1;
        }

        workerCombo.SelectionChanged += (_, _) => SyncWorkerOptions();
        modelSearch.TextChanged += (_, _) => SyncWorkerOptions();
        SyncWorkerOptions();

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

        if (await dialog.ShowAsync() == ContentDialogResult.Primary &&
            workerCombo.SelectedItem is AgentWorker selectedWorker &&
            projectCombo.SelectedItem is Codebase selectedProject &&
            modelCombo.SelectedItem is WorkerModelOption selectedModel)
        {
            try
            {
                var session = await App.Controller.StartSessionAsync(selectedWorker, selectedProject, promptBox.Text, selectedModel.Id);
                SessionsListView.SelectedItem = session;
                _selectedSession = session;
                RenderSelectedSession();
            }
            catch (Exception ex)
            {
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
            App.Controller.SelectModel(_selectedSession, option.Id);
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
        var models = App.Controller.ModelsFor(_selectedSession);
        ChatModelPicker.ItemsSource = models;
        ChatModelPicker.DisplayMemberPath = nameof(WorkerModelOption.Id);
        ChatModelPicker.SelectedItem = models.FirstOrDefault(m => m.Id == _selectedSession.Model);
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
                agentCardStack.Children.Add(new TextBlock
                {
                    Text = $"Error: {turn.Error}",
                    Foreground = new SolidColorBrush(ColorHelper.FromArgb(255, 248, 113, 113)),
                    TextWrapping = TextWrapping.Wrap,
                    IsTextSelectionEnabled = true
                });
                var retryBtn = new Button { Content = "Retry Turn" };
                retryBtn.Click += async (_, _) =>
                {
                    await App.Controller.RetryLastTurnAsync(_selectedSession);
                    RenderSelectedSession();
                };
                agentCardStack.Children.Add(retryBtn);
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
