using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;

namespace AIAccountSwitcher;

internal sealed record ClaudeProc(Process Process, string Path);

/// <summary>실행 중인 Claude 데스크톱 앱을 찾고, 끝내고, 다시 켠다.</summary>
internal static class ClaudeProcesses
{
    private const string ProcessName = "claude";

    // 터미널용 Claude Code 도 claude.exe 라, 폴더에 이 파일이 있는 것만 데스크톱 앱으로 본다
    private static readonly string AppBundle = System.IO.Path.Combine("resources", "app.asar");

    private const string StoreMarker = @"\WindowsApps\";
    private const string StoreAppName = "Claude";

    // 끝내 달라고 한 뒤 스스로 끝나기를 기다리는 시간. 돌던 대화를 멈추느라 오래 걸릴 수 있다.
    private static readonly TimeSpan QuitGrace = TimeSpan.FromSeconds(20);
    private static readonly TimeSpan KillWait = TimeSpan.FromSeconds(10);
    private static readonly TimeSpan PollInterval = TimeSpan.FromMilliseconds(300);

    // 프로세스가 사라진 뒤 쿠키 파일의 잠금이 풀리기를 기다리는 시간
    private static readonly TimeSpan ReleaseWait = TimeSpan.FromMilliseconds(700);

    private const uint WmEndSession = 0x0016;
    private const int EndSessionCloseApp = 0x1;
    private const uint SmtoAbortIfHung = 0x2;
    private const uint SendTimeoutMs = 2000;

    private const uint SnapProcess = 0x2;
    private static readonly IntPtr InvalidHandle = new(-1);

    // 조상을 거슬러 오르는 최대 단계. 프로세스 ID 재사용으로 고리가 생겨도 멈춘다.
    private const int MaxAncestors = 32;

    /// <summary>실행 파일 경로만 보고 Claude 데스크톱 앱인지 가린다.</summary>
    public static bool IsDesktopApp(string path) =>
        System.IO.Path.GetFileNameWithoutExtension(path).Equals(ProcessName, StringComparison.OrdinalIgnoreCase)
        && File.Exists(System.IO.Path.Combine(System.IO.Path.GetDirectoryName(path) ?? "", AppBundle));

    public static List<ClaudeProc> Find()
    {
        var found = new List<ClaudeProc>();
        foreach (var process in Process.GetProcessesByName(ProcessName))
        {
            var path = CodexProcesses.GetPath(process.Id);
            if (path != null && IsDesktopApp(path))
                found.Add(new ClaudeProc(process, path));
            else
                process.Dispose();
        }

        return found;
    }

    public static bool IsRunning()
    {
        var procs = Find();
        foreach (var proc in procs)
            proc.Process.Dispose();
        return procs.Count > 0;
    }

    /// <summary>스토어판의 실행 ID. 실행 중인 앱에서 읽고, 못 읽으면 설치 폴더 이름에서 만든다.</summary>
    public static string? FindAppId(IReadOnlyList<ClaudeProc> procs)
    {
        foreach (var proc in procs)
        {
            if (CodexProcesses.ReadAppId(proc.Process.Id) is { } appId)
                return appId;
        }

        return procs.Select(p => AppIdFromPath(p.Path)).FirstOrDefault(id => id != null);
    }

    /// <summary>
    /// ...\WindowsApps\Claude_버전_x64__게시자\app\Claude.exe 에서 "Claude_게시자!Claude" 를 만든다.
    /// 스토어판이 아니면 null.
    /// </summary>
    public static string? AppIdFromPath(string exe)
    {
        if (!exe.Contains(StoreMarker, StringComparison.OrdinalIgnoreCase))
            return null;

        var package = System.IO.Path.GetFileName(System.IO.Path.GetDirectoryName(System.IO.Path.GetDirectoryName(exe)) ?? "");
        var nameEnd = package.IndexOf('_');
        var publisherStart = package.LastIndexOf("__", StringComparison.Ordinal);
        return nameEnd <= 0 || publisherStart < 0
            ? null
            : $"{package[..nameEnd]}_{package[(publisherStart + 2)..]}!{StoreAppName}";
    }

    /// <summary>
    /// Claude 를 끝낸다. 창 닫기 요청은 Claude 가 알림 영역으로 숨는 것으로 받아들이므로,
    /// 설치 프로그램처럼 "Windows 가 앱을 닫는다" 고 알린다. 그러면 돌던 대화를 멈추고 스스로 끝난다.
    /// 끝내 남으면 예외를 던진다.
    /// </summary>
    public static void Quit()
    {
        // #01. 끝내 달라고 알리고 기다린다
        var procs = Find();
        if (procs.Count == 0)
            return;

        EndSession(procs.Select(p => (uint)p.Process.Id).ToHashSet());
        if (WaitGone(QuitGrace))
            return;

        // #02. 남은 것은 강제로 끝낸다. 자식까지 끝내면 Claude 의 터미널에서 띄운 다른 프로그램도 같이 죽는다.
        foreach (var proc in Find())
        {
            try
            {
                proc.Process.Kill();
            }
            catch (Exception ex) when (ex is InvalidOperationException or Win32Exception)
            {
                // 이미 끝났거나 권한이 없는 프로세스. 남았는지는 아래에서 다시 본다.
            }
        }

        if (!WaitGone(KillWait))
            throw new InvalidOperationException("Claude 를 닫지 못했습니다. Claude 를 직접 종료한 뒤 다시 시도해 주세요.");
    }

    /// <summary>Claude 를 켠다. 스토어판은 실행 파일로 켤 수 없어 실행 ID 로 켠다. 켤 방법을 못 찾으면 false.</summary>
    public static bool Launch(string? exe, string? appId)
    {
        appId ??= exe == null ? InstalledAppId() : AppIdFromPath(exe);
        if (appId != null)
            return Start("explorer.exe", $@"shell:AppsFolder\{appId}");

        var local = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        string?[] candidates =
        [
            exe,
            System.IO.Path.Combine(local, "AnthropicClaude", "claude.exe"),
            System.IO.Path.Combine(local, "Programs", "Claude", "Claude.exe"),
        ];
        return candidates.FirstOrDefault(File.Exists) is { } found && Start(found, "");
    }

    /// <summary>
    /// 이 프로그램이 Claude 앱 아래에서(예: Claude 안의 터미널에서) 시작됐는지.
    /// Claude 는 끝날 때 자기가 띄운 프로그램도 끝내므로, 그대로 두면 전환 도중에 이 프로그램이 죽는다.
    /// </summary>
    public static bool IsInsideClaude()
    {
        var claude = Find().Select(p => p.Process.Id).ToHashSet();
        return claude.Count > 0 && HasAncestor(Environment.ProcessId, claude, ParentIds());
    }

    /// <summary>
    /// 터미널이나 편집기 확장에서 도는 Claude Code. 데스크톱 앱과, 그 앱이 Code 탭용으로 띄운 것은 뺀다.
    /// npm 으로 설치해 node.exe 로 도는 것은 찾지 못한다.
    /// </summary>
    public static List<Process> FindTerminal()
    {
        var all = Process.GetProcessesByName(ProcessName).Select(p => (Process: p, Path: CodexProcesses.GetPath(p.Id))).ToList();
        var desktop = all.Where(p => p.Path != null && IsDesktopApp(p.Path)).Select(p => p.Process.Id).ToHashSet();
        var parents = ParentIds();
        var desktopData = ClaudeFiles.Find()?.Dir;

        var found = new List<Process>();
        foreach (var (process, path) in all)
        {
            if (!desktop.Contains(process.Id) && IsTerminalPath(path, desktopData) && !HasAncestor(process.Id, desktop, parents))
                found.Add(process);
            else
                process.Dispose();
        }

        return found;
    }

    /// <summary>경로를 못 읽은 것과 데스크톱 앱의 데이터 폴더 안에 있는 것은 터미널용으로 보지 않는다.</summary>
    public static bool IsTerminalPath(string? path, string? desktopDataDir) =>
        path != null && !IsDesktopApp(path)
        && (desktopDataDir == null
            || !path.StartsWith(desktopDataDir.TrimEnd(System.IO.Path.DirectorySeparatorChar) + System.IO.Path.DirectorySeparatorChar,
                StringComparison.OrdinalIgnoreCase));

    public static bool IsTerminalRunning()
    {
        var procs = FindTerminal();
        foreach (var process in procs)
            process.Dispose();
        return procs.Count > 0;
    }

    /// <summary>터미널 Claude Code 를 끝낸다. 콘솔 프로그램이라 창 닫기를 부탁할 길이 없어 바로 끝낸다.</summary>
    public static void KillTerminal(IReadOnlyList<Process> procs)
    {
        foreach (var process in procs)
        {
            try
            {
                process.Kill(entireProcessTree: true);
                process.WaitForExit(KillWait);
            }
            catch (Exception ex) when (ex is InvalidOperationException or Win32Exception)
            {
                // 이미 끝난 프로세스
            }
            finally
            {
                process.Dispose();
            }
        }
    }

    private static bool HasAncestor(int id, HashSet<int> ancestors, Dictionary<int, int> parents)
    {
        for (var step = 0; step < MaxAncestors && parents.TryGetValue(id, out var parent) && parent != 0; step++)
        {
            if (ancestors.Contains(parent))
                return true;
            id = parent;
        }

        return false;
    }

    // 설치된 스토어판의 패키지 폴더 이름에서 실행 ID 를 만든다
    private static string? InstalledAppId()
    {
        var packages = System.IO.Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Packages");
        if (!Directory.Exists(packages))
            return null;

        var family = Directory.GetDirectories(packages, $"{StoreAppName}_*").Select(System.IO.Path.GetFileName).FirstOrDefault();
        return family == null ? null : $"{family}!{StoreAppName}";
    }

    private static bool Start(string file, string arguments)
    {
        try
        {
            using var started = Process.Start(new ProcessStartInfo(file, arguments) { UseShellExecute = false });
            return true;
        }
        catch (Win32Exception)
        {
            return false;
        }
    }

    private static void EndSession(HashSet<uint> processIds)
    {
        EnumWindows(
            (window, _) =>
            {
                GetWindowThreadProcessId(window, out var processId);
                if (processIds.Contains(processId))
                    SendMessageTimeout(window, WmEndSession, 1, EndSessionCloseApp, SmtoAbortIfHung, SendTimeoutMs, out _);
                return true;
            },
            IntPtr.Zero);
    }

    private static bool WaitGone(TimeSpan timeout)
    {
        var watch = Stopwatch.StartNew();
        while (watch.Elapsed < timeout)
        {
            if (!IsRunning())
            {
                Thread.Sleep(ReleaseWait);
                return true;
            }

            Thread.Sleep(PollInterval);
        }

        return false;
    }

    // 실행 중인 모든 프로세스의 부모
    private static Dictionary<int, int> ParentIds()
    {
        var parents = new Dictionary<int, int>();
        var snapshot = CreateToolhelp32Snapshot(SnapProcess, 0);
        if (snapshot == InvalidHandle)
            return parents;

        try
        {
            var entry = new ProcessEntry { Size = (uint)Marshal.SizeOf<ProcessEntry>() };
            for (var more = Process32First(snapshot, ref entry); more; more = Process32Next(snapshot, ref entry))
                parents[(int)entry.ProcessId] = (int)entry.ParentProcessId;
        }
        finally
        {
            CloseHandle(snapshot);
        }

        return parents;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct ProcessEntry
    {
        public uint Size;
        public uint Usage;
        public uint ProcessId;
        public IntPtr DefaultHeapId;
        public uint ModuleId;
        public uint Threads;
        public uint ParentProcessId;
        public int PriorityBase;
        public uint Flags;

        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)]
        public string ExeFile;
    }

    private delegate bool EnumWindowsProc(IntPtr window, IntPtr param);

    [DllImport("user32.dll")]
    private static extern bool EnumWindows(EnumWindowsProc callback, IntPtr param);

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr window, out uint processId);

    [DllImport("user32.dll", EntryPoint = "SendMessageTimeoutW")]
    private static extern IntPtr SendMessageTimeout(
        IntPtr window, uint message, nint wParam, nint lParam, uint flags, uint timeoutMs, out nint result);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr CreateToolhelp32Snapshot(uint flags, uint processId);

    [DllImport("kernel32.dll", EntryPoint = "Process32FirstW", CharSet = CharSet.Unicode)]
    private static extern bool Process32First(IntPtr snapshot, ref ProcessEntry entry);

    [DllImport("kernel32.dll", EntryPoint = "Process32NextW", CharSet = CharSet.Unicode)]
    private static extern bool Process32Next(IntPtr snapshot, ref ProcessEntry entry);

    [DllImport("kernel32.dll")]
    private static extern bool CloseHandle(IntPtr handle);
}
