using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;

namespace AIAccountSwitcher;

internal enum CodexKind { None, DesktopApp, DesktopChild, Cli }

internal sealed record CodexProc(Process Process, string Path, CodexKind Kind);

/// <summary>실행 중인 Codex 를 찾고, 닫고, 다시 켠다.</summary>
internal static class CodexProcesses
{
    /// <summary>스토어판 Codex 데스크톱 앱의 실행 ID. 실행 중인 앱에서 읽은 값이 있으면 그쪽을 쓴다.</summary>
    public const string DefaultAppId = "OpenAI.Codex_2p2nqsd0c76g0!App";

    // 스토어 앱이 설치되는 폴더 아래의 Codex 패키지 이름 머리. 본체와 런타임 패키지가 모두 이 이름으로 시작한다.
    private const string PackageMarker = @"\WindowsApps\OpenAI.Codex";
    private const string AppPackageMarker = @"\WindowsApps\OpenAI.Codex_";
    private const string DesktopExe = "ChatGPT.exe";
    private const string CliExe = "codex.exe";

    private const uint ProcessQueryLimitedInformation = 0x1000;

    // 실행 ID 를 받는 버퍼 크기. Windows 가 정한 최대 길이(130)보다 넉넉하게 잡는다.
    private const int AppIdCapacity = 512;
    private const int PathCapacity = 1024;

    // 강제 종료 뒤 프로세스가 사라지기를 기다리는 시간
    private static readonly TimeSpan KillWait = TimeSpan.FromSeconds(5);

    /// <summary>실행 파일 경로만 보고 Codex 인지 가린다.</summary>
    public static CodexKind Classify(string path)
    {
        var file = System.IO.Path.GetFileName(path);
        if (path.Contains(PackageMarker, StringComparison.OrdinalIgnoreCase))
        {
            var isMain = path.Contains(AppPackageMarker, StringComparison.OrdinalIgnoreCase)
                         && file.Equals(DesktopExe, StringComparison.OrdinalIgnoreCase);
            return isMain ? CodexKind.DesktopApp : CodexKind.DesktopChild;
        }

        return file.Equals(CliExe, StringComparison.OrdinalIgnoreCase) ? CodexKind.Cli : CodexKind.None;
    }

    public static List<CodexProc> Find()
    {
        var found = new List<CodexProc>();
        var self = Environment.ProcessId;
        foreach (var process in Process.GetProcesses())
        {
            // 경로를 읽을 수 없는 프로세스(서비스 등)는 건드리지 않는다
            var path = process.Id == self ? null : GetPath(process.Id);
            var kind = path == null ? CodexKind.None : Classify(path);
            if (kind == CodexKind.None)
                process.Dispose();
            else
                found.Add(new CodexProc(process, path!, kind));
        }

        return found;
    }

    public static string Describe(IReadOnlyList<CodexProc> procs)
    {
        var parts = new List<string>();
        if (procs.Any(p => p.Kind is CodexKind.DesktopApp or CodexKind.DesktopChild))
            parts.Add("Codex 데스크톱 앱");
        var cli = procs.Count(p => p.Kind == CodexKind.Cli);
        if (cli > 0)
            parts.Add($"Codex CLI {cli}개");
        return string.Join(", ", parts);
    }

    /// <summary>실행 중인 데스크톱 앱에서 실행 ID 를 읽는다.</summary>
    public static string? FindAppId(IReadOnlyList<CodexProc> procs)
    {
        foreach (var proc in procs.Where(p => p.Kind == CodexKind.DesktopApp))
        {
            if (ReadAppId(proc.Process.Id) is { } appId)
                return appId;
        }

        return null;
    }

    /// <summary>스토어 앱 프로세스의 실행 ID. 스토어 앱이 아니거나 읽을 수 없으면 null.</summary>
    internal static string? ReadAppId(int processId)
    {
        var handle = OpenProcess(ProcessQueryLimitedInformation, false, processId);
        if (handle == IntPtr.Zero)
            return null;

        try
        {
            var length = (uint)AppIdCapacity;
            var buffer = new StringBuilder(AppIdCapacity);
            return GetApplicationUserModelId(handle, ref length, buffer) == 0 && buffer.Length > 0 ? buffer.ToString() : null;
        }
        finally
        {
            CloseHandle(handle);
        }
    }

    /// <summary>닫기를 먼저 요청하고, 남은 것은 강제로 끝낸다. 끝내 남으면 예외를 던진다.</summary>
    public static void CloseAll(IReadOnlyList<CodexProc> procs, TimeSpan grace)
    {
        // #01. 창을 가진 본체에 닫기를 요청한다
        var asked = false;
        foreach (var proc in procs.Where(p => p.Kind == CodexKind.DesktopApp))
        {
            try
            {
                if (proc.Process.MainWindowHandle != IntPtr.Zero)
                    asked |= proc.Process.CloseMainWindow();
            }
            catch (InvalidOperationException)
            {
                // 그 사이에 끝난 프로세스
            }
        }

        // #02. 스스로 끝나기를 기다린다
        if (asked)
            WaitForExit(procs, grace);

        // #03. 남은 것은 강제로 끝낸다
        Kill(procs);
        WaitForExit(procs, KillWait);

        // #04. 그 사이에 새로 뜬 것까지 한 번 더 훑는다
        var left = Find();
        if (left.Count == 0)
            return;

        Kill(left);
        WaitForExit(left, KillWait);
        if (Find().Count > 0)
            throw new InvalidOperationException("Codex 를 닫지 못했습니다. Codex 를 직접 닫은 뒤 다시 시도해 주세요.");
    }

    /// <summary>데스크톱 앱이 설치돼 있지 않으면 false.</summary>
    public static bool LaunchDesktop(string appId)
    {
        var family = appId.Split('!')[0];
        var packages = System.IO.Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Packages", family);
        if (!Directory.Exists(packages))
            return false;

        using var started = Process.Start(new ProcessStartInfo("explorer.exe", $@"shell:AppsFolder\{appId}")
        {
            UseShellExecute = false,
        });
        return true;
    }

    private static void Kill(IEnumerable<CodexProc> procs)
    {
        foreach (var proc in procs)
        {
            try
            {
                if (!proc.Process.HasExited)
                    proc.Process.Kill(entireProcessTree: true);
            }
            catch (Exception ex) when (ex is InvalidOperationException or Win32Exception or AggregateException)
            {
                // 이미 끝났거나 권한이 없는 프로세스. 남았는지는 뒤에서 다시 훑어 확인한다.
            }
        }
    }

    private static void WaitForExit(IEnumerable<CodexProc> procs, TimeSpan timeout)
    {
        var until = Stopwatch.StartNew();
        foreach (var proc in procs)
        {
            var left = timeout - until.Elapsed;
            try
            {
                proc.Process.WaitForExit(left > TimeSpan.Zero ? left : TimeSpan.Zero);
            }
            catch (Exception ex) when (ex is InvalidOperationException or Win32Exception)
            {
                // 이미 끝난 프로세스
            }
        }
    }

    internal static string? GetPath(int processId)
    {
        var handle = OpenProcess(ProcessQueryLimitedInformation, false, processId);
        if (handle == IntPtr.Zero)
            return null;

        try
        {
            var size = (uint)PathCapacity;
            var buffer = new StringBuilder(PathCapacity);
            return QueryFullProcessImageName(handle, 0, buffer, ref size) ? buffer.ToString() : null;
        }
        finally
        {
            CloseHandle(handle);
        }
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr OpenProcess(uint access, bool inheritHandle, int processId);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern bool QueryFullProcessImageName(IntPtr process, uint flags, StringBuilder path, ref uint size);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetApplicationUserModelId(IntPtr process, ref uint length, StringBuilder appId);

    [DllImport("kernel32.dll")]
    private static extern bool CloseHandle(IntPtr handle);
}
