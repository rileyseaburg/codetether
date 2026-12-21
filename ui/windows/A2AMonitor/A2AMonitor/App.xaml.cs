using A2AMonitor.Services;
using Microsoft.UI.Xaml;

namespace A2AMonitor;

public partial class App : Application
{
    public static AuthService Auth { get; } = new();
    public static A2AClient Client { get; } = new(Auth);
    public static WorkSessionController Controller { get; } = new(Client, Auth);

    private Window? _mainWindow;

    public App()
    {
        InitializeComponent();
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        _mainWindow = new MainWindow();
#if DEBUG
        _mainWindow.Title += " (Debug)";
        Controller.PropertyChanged += (_, change) =>
        {
            if (change.PropertyName == nameof(Controller.IsRefreshing) && !Controller.IsRefreshing)
            {
                var state = string.IsNullOrWhiteSpace(Controller.ErrorMessage) ? "refreshed" : "refresh error";
                _mainWindow.Title = $"A2A Monitor (Debug) - {Controller.Tasks.Count} tasks, {state}";
            }
        };
#endif
        _mainWindow.Activate();
    }
}
