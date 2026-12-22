namespace AIAccountSwitcher;

internal static class Program
{
    [STAThread]
    private static void Main(string[] args)
    {
        if (UpdateInstaller.TryApply(args))
            return;

        // Claude 안에서 시작됐으면 탐색기를 거쳐 밖에서 다시 시작한다
        if (RelaunchOutsideClaude())
            return;

        // 알림 영역에 아이콘이 둘 뜨지 않게 하나만 실행한다
        using var mutex = new Mutex(true, @"Local\AIAccountSwitcher", out var first);
        if (!first)
            return;

        ApplicationConfiguration.Initialize();

        var profile = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        var codexHome = Environment.GetEnvironmentVariable("CODEX_HOME");
        if (string.IsNullOrWhiteSpace(codexHome))
            codexHome = Path.Combine(profile, ".codex");
        var dataDir = Path.Combine(profile, DataFolder);

        AppLog.Init(dataDir);
        Application.ThreadException += (_, e) => AppLog.Write($"[오류] 처리 안 된 예외 {e.Exception}");
        AppDomain.CurrentDomain.UnhandledException += (_, e) => AppLog.Write($"[오류] 처리 안 된 예외 {e.ExceptionObject}");

        AppLog.Write(
            $"[시작] 버전={TrayApp.AppVersion} codexHome={codexHome} claude={ClaudeFiles.Find()?.Dir ?? "없음"} claudeCode={ClaudeCodeFiles.Find()?.Dir ?? "없음"}");
        var codex = new AccountStore(codexHome, dataDir);
        var claude = new ClaudeStore(Path.Combine(dataDir, "claude"), ClaudeFiles.Find);
        var code = new ClaudeCodeStore(Path.Combine(dataDir, "claude-code"), ClaudeCodeFiles.Find);

        // 마지막으로 읽은 사용량은 파일에 두어, 다시 띄운 직후에도 보이게 한다
        var usageCache = new UsageCache(Path.Combine(dataDir, "usage.json"));
        var codexUsage = new UsageMonitor(UsageHttp.CodexSource(codex, UsageHttp.FetchCodexAsync), cache: usageCache, scope: "codex");
        var claudeUsage = new UsageMonitor(
            new UsageSource(() => claude.Accounts, claude.Stamp, claude.Bearer, UsageHttp.FetchClaudeAsync, UsageFormat.ParseClaude),
            cache: usageCache, scope: "claude");
        var codeUsage = new UsageMonitor(
            new UsageSource(() => code.Accounts, code.Stamp, code.Bearer, UsageHttp.FetchClaudeAsync, UsageFormat.ParseClaude),
            cache: usageCache, scope: "claude-code");
        using var app = new TrayApp(codex, codexUsage, claude, claudeUsage, code, codeUsage, UsageHttp.FetchClaudeProfileAsync);
        app.InitializeAutoStart();
        UpdateInstaller.SignalStartup(args);
        app.StartUpdateCheck();
        Application.Run(app);
        AppLog.Write("[종료]");
    }

    private const string DataFolder = ".ai-account-switcher";

    // 다시 시작이 끝없이 되풀이되지 않게, 이 시간 안에는 한 번만 한다
    private static readonly TimeSpan RelaunchGuard = TimeSpan.FromSeconds(30);

    private static bool RelaunchOutsideClaude()
    {
        if (Environment.ProcessPath is not { } exe || !ClaudeProcesses.IsInsideClaude())
            return false;

        try
        {
            var marker = new FileInfo(Path.Combine(Path.GetTempPath(), "ai-account-switcher-relaunched"));
            if (marker.Exists && DateTime.UtcNow - marker.LastWriteTimeUtc < RelaunchGuard)
                return false;

            File.WriteAllBytes(marker.FullName, []);
            using var started = System.Diagnostics.Process.Start("explorer.exe", $"\"{exe}\"");
            return true;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or System.ComponentModel.Win32Exception)
        {
            return false;
        }
    }
}

/// <summary>데이터 폴더의 switcher.log 에 한 줄씩 적는다. 토큰 값은 적지 않는다.</summary>
internal static class AppLog
{
    // 이 크기를 넘으면 옛 로그 하나만 남기고 새로 시작한다
    private const long MaxBytes = 1024 * 1024;

    private static readonly Lock Gate = new();
    private static string? _path;

    public static void Init(string dataDir)
    {
        Directory.CreateDirectory(dataDir);
        _path = Path.Combine(dataDir, "switcher.log");
    }

    public static void Write(string message)
    {
        if (_path == null)
            return;

        lock (Gate)
        {
            try
            {
                var file = new FileInfo(_path);
                if (file.Exists && file.Length > MaxBytes)
                    File.Move(_path, _path + ".old", overwrite: true);
                File.AppendAllText(_path, $"{DateTime.Now:yyyy-MM-dd HH:mm:ss} {message}{Environment.NewLine}");
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
            {
                // 로그를 못 적어도 프로그램은 계속 돈다
            }
        }
    }
}
