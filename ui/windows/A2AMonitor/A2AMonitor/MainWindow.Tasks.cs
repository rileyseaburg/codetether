using System.ComponentModel;
using A2AMonitor.Models;
using A2AMonitor.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;

namespace A2AMonitor;

public sealed partial class MainWindow
{
    private int _page = 1, _size = 10;
    private string _sort = "Created";
    private bool _descending = true, _settingFilters;
    private TaskDetails? _details;
    private ToggleButton? _openRow;

    private void OnTaskRefresh(object? sender, PropertyChangedEventArgs e)
    {
        if (e.PropertyName != nameof(WorkSessionController.IsRefreshing) || !App.Auth.IsAuthenticated) return;
        if (App.Controller.IsRefreshing)
        {
            TaskCount.Text = "Refreshing…";
            return;
        }
        _settingFilters = true;
        var selected = TaskStatus.SelectedItem as string;
        var states = App.Controller.Tasks.Select(t => new TaskRow(t).Status).Distinct().Order().Prepend("All statuses").ToList();
        TaskStatus.ItemsSource = states;
        TaskStatus.SelectedIndex = Math.Max(0, states.IndexOf(selected ?? ""));
        _settingFilters = false;
        ShowTasks();
        UpdateFleetSummary();
    }

    private void ResetTasks()
    {
        CloseTaskDetails();
        _settingFilters = true;
        _page = 1;
        TaskSearch.Text = "";
        TaskStatus.ItemsSource = null;
        TasksListView.ItemsSource = null;
        TaskPager.Children.Clear();
        TaskCount.Text = TaskRange.Text = "";
        TaskEmpty.Text = "Loading tasks…";
        TaskEmpty.Visibility = Visibility.Visible;
        _settingFilters = false;
    }

    private void OnTaskViewportChanged(object sender, SizeChangedEventArgs e) => TaskTable.Width = Math.Max(730, e.NewSize.Width);
    private void OnTaskFilter(object sender, SelectionChangedEventArgs e) => FirstTaskPage();
    private void OnTaskSearch(object sender, TextChangedEventArgs e) => FirstTaskPage();
    private void OnTaskSize(object sender, SelectionChangedEventArgs e)
    {
        if (((ComboBox)sender).SelectedItem is ComboBoxItem item && int.TryParse(item.Tag?.ToString(), out var size))
        {
            _size = size;
            FirstTaskPage();
        }
    }

    private void FirstTaskPage()
    {
        if (_settingFilters || TaskPager == null || !App.Auth.IsAuthenticated) return;
        _page = 1;
        ShowTasks();
    }

    private void OnTaskSort(object sender, RoutedEventArgs e)
    {
        var key = (string)((Button)sender).Tag;
        _descending = key == _sort ? !_descending : key is "Created" or "Priority";
        _sort = key;
        foreach (var button in TaskHeaders.Children.OfType<Button>())
        {
            var label = (string)button.Tag switch { "Title" => "Task", "Agent" => "Agent / model", var name => name };
            button.Content = label + ((string)button.Tag == key ? (_descending ? " ↓" : " ↑") : "");
        }
        FirstTaskPage();
    }

    private void ShowTasks()
    {
        CloseTaskDetails();
        var status = TaskStatus.SelectedIndex > 0 ? TaskStatus.SelectedItem as string : "";
        var names = App.Controller.Workspaces.GroupBy(w => w.Id).ToDictionary(g => g.Key, g => g.First().Name);
        var page = TaskPage.Create(App.Controller.Tasks, TaskSearch.Text, status ?? "", _sort, _descending, _page, _size, names);
        _page = page.Number;
        TaskCount.Text = $"{page.Total} of {App.Controller.Tasks.Count}";
        TaskEmpty.Visibility = page.Total == 0 ? Visibility.Visible : Visibility.Collapsed;
        TaskEmpty.Text = App.Controller.Tasks.Count > 0 ? "No matching tasks. Try another filter." :
            App.Controller.ErrorMessage == null ? "No tasks yet. Start a new chat." : "Tasks unavailable. Refresh to retry.";
        // Rows are native XAML: TasksListView instantiates TaskRowTemplate per TaskRow and the
        // TaskStatusBrush converter colours each pill, which stays correct under container recycling.
        TasksListView.ItemsSource = page.Rows;
        if (page.Rows.Count > 0) TasksListView.ScrollIntoView(page.Rows[0], ScrollIntoViewAlignment.Leading);

        var start = (_page - 1) * _size;
        TaskRange.Text = page.Total == 0 ? "0 results" : $"{start + 1}–{start + page.Rows.Count} of {page.Total}";
        TaskPager.Children.Clear();
        void Link(string text, int target, string name)
        {
            var current = target == _page;
            var link = new Button { Content = text, MinWidth = 32, Padding = new Thickness(8, 4, 8, 4),
                IsEnabled = target >= 1 && target <= page.Pages && !current };
            if (current)
            {
                link.Style = (Style)Application.Current.Resources["AccentButtonStyle"];
                link.IsEnabled = true;
            }
            Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(link, name);
            link.Click += (_, _) => { if (!current) { _page = target; ShowTasks(); } };
            TaskPager.Children.Add(link);
        }
        Link("‹", _page - 1, "Previous page");
        var first = Math.Max(1, Math.Min(_page - 2, page.Pages - 4));
        for (int n = first; n <= Math.Min(page.Pages, first + 4); n++) Link(n.ToString(), n, $"Page {n} of {page.Pages}");
        Link("›", _page + 1, "Next page");
    }

    private void OnTaskExpand(object sender, RoutedEventArgs e)
    {
        var button = (ToggleButton)sender;
        var open = button.IsChecked == true;
        CloseTaskDetails();
        if (!open) return;
        _openRow = button;
        SetChevron(button, "\uE70D");
        _details = new TaskDetails();
        _details.NewChatRequested += StartNewChat;
        ((StackPanel)button.Parent).Children.Add(_details);
        _details.Open(((TaskRow)button.DataContext).Task, _backgroundCts?.Token ?? default);
        button.StartBringIntoView(new BringIntoViewOptions { VerticalAlignmentRatio = 0.0 });
    }

    private void CloseTaskDetails()
    {
        if (_openRow == null || _details == null) return;
        _details.CloseDetails();
        if (_openRow.Parent is StackPanel host)
        {
            host.Children.Remove(_details);
            SetChevron(_openRow, "\uE76C");
        }
        _openRow.IsChecked = false;
        _openRow = null;
        _details = null;
    }
}