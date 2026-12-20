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
        _mainWindow.Activate();
    }
}
