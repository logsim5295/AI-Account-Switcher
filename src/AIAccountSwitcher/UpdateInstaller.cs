using System.Diagnostics;
using System.Security.Cryptography;

namespace AIAccountSwitcher;

internal static class UpdateInstaller
{
    private const string StartupEvent = @"Local\AIAccountSwitcher.Update.";
    private const string BackupSuffix = ".previous.exe";
    private const string Apply = "--apply-update";
    private const string Updated = "--after-update";

    public static async Task InstallAsync(UpdateClient client, AppUpdate update, CancellationToken token)
    {
        // 개발용 빌드에서는 DLL과 호스트가 분리돼 있어 exe 하나만 바꿀 수 없다.
#pragma warning disable IL3000 // 단일 파일로 게시된 앱인지 확인하는 용도
        if (typeof(Program).Assembly.Location.Length != 0 || Environment.ProcessPath is not { } exe)
            throw new InvalidOperationException("단일 실행 파일로 배포된 앱에서만 업데이트할 수 있습니다.");
#pragma warning restore IL3000

        var id = Guid.NewGuid().ToString("N");
        var staged = $"{exe}.{id}.download";
        var backup = exe + BackupSuffix;
        try
        {
            await client.DownloadAsync(update, staged, token);
            UpdateClient.CheckExecutable(staged, update.Version);
            token.ThrowIfCancellationRequested();

            // .NET 단일 파일은 종료할 때도 원본에서 DLL을 읽을 수 있다.
            // 기존 버전의 사본을 교체 도우미로 실행해 원본 프로세스가 끝날 때까지 기다린다.
            await Task.Run(() =>
            {
                if (File.Exists(backup))
                {
                    if (FileVersionInfo.GetVersionInfo(backup).OriginalFilename != "AIAccountSwitcher.dll")
                        throw new IOException("백업할 위치에 다른 파일이 있습니다.");
                    File.Delete(backup);
                }
                File.Copy(exe, backup);
            }, token);
            token.ThrowIfCancellationRequested();
            await StartAndWaitAsync(backup, id, Apply, Environment.ProcessId.ToString(), update.Sha256);
        }
        catch
        {
            DeleteDownload(staged);
            throw;
        }
    }

    // 교체 도우미는 계정 저장소나 트레이를 초기화하지 않는다.
    public static bool TryApply(string[] args)
    {
        if (args is not [Apply, ..])
            return false;
        if (args is not [_, var id, var pid, var digest] || !Guid.TryParseExact(id, "N", out _) ||
            !int.TryParse(pid, out var parentId) || Environment.ProcessPath is not { } backup ||
            !backup.EndsWith(BackupSuffix, StringComparison.OrdinalIgnoreCase))
            return true;

        var exe = backup[..^BackupSuffix.Length];
        var staged = $"{exe}.{id}.download";
        var handedOff = false;
        var parentExited = false;
        try
        {
            using var parent = Process.GetProcessById(parentId);
            if (!string.Equals(parent.MainModule?.FileName, exe, StringComparison.OrdinalIgnoreCase) ||
                !EventWaitHandle.TryOpenExisting(StartupEvent + id, out var ready))
                return true;
            using (ready)
            {
                if (!ready.Set())
                    return true;
                handedOff = true;
            }

            parentExited = parent.WaitForExit(30000);
            if (!parentExited)
                throw new IOException("기존 앱이 종료되지 않았습니다.");

            using (var file = File.OpenRead(staged))
            {
                if (!Convert.ToHexString(SHA256.HashData(file)).Equals(digest, StringComparison.OrdinalIgnoreCase))
                    throw new InvalidDataException("설치 전 파일 검증에 실패했습니다.");
            }
            ReplaceAsync(exe, staged, path => StartAndWaitAsync(path, Guid.NewGuid().ToString("N"), Updated))
                .GetAwaiter().GetResult();
        }
        catch (Exception ex)
        {
            if (handedOff)
            {
                var message = $"업데이트를 완료하지 못했습니다.\n{ex.Message}\n\n이전 버전은 다음 위치에 있습니다.\n{backup}";
                MessageBox.Show(message, "AI Account Switcher", MessageBoxButtons.OK, MessageBoxIcon.Error);
                if (parentExited && File.Exists(exe))
                {
                    try { Start(exe).Dispose(); }
                    catch (System.ComponentModel.Win32Exception) { /* 안내한 백업 파일로 직접 복구한다. */ }
                }
            }
        }
        finally
        {
            if (handedOff)
                DeleteDownload(staged);
        }
        return true;
    }

    internal static async Task ReplaceAsync(string exe, string staged, Func<string, Task> restart)
    {
        File.Replace(staged, exe, null);
        try
        {
            await restart(exe);
        }
        catch
        {
            File.Copy(exe + BackupSuffix, exe, overwrite: true);
            throw;
        }
    }

    public static void SignalStartup(string[] args)
    {
        if (args is [Updated, var id] && Guid.TryParseExact(id, "N", out _) &&
            EventWaitHandle.TryOpenExisting(StartupEvent + id, out var ready))
        {
            using (ready)
                ready.Set();
        }
    }

    private static Process Start(string exe, params string[] args)
    {
        var info = new ProcessStartInfo(exe) { UseShellExecute = false, WorkingDirectory = Path.GetDirectoryName(exe)! };
        foreach (var arg in args)
            info.ArgumentList.Add(arg);
        return Process.Start(info) ?? throw new IOException("앱을 시작하지 못했습니다.");
    }

    private static async Task StartAndWaitAsync(string exe, string id, string mode, params string[] args)
    {
        using var ready = new EventWaitHandle(false, EventResetMode.ManualReset, StartupEvent + id);
        using var process = Start(exe, [mode, id, .. args]);
        var watch = Stopwatch.StartNew();
        while (!ready.WaitOne(0))
        {
            if (process.HasExited || watch.Elapsed >= TimeSpan.FromSeconds(30))
                throw new IOException("업데이트 프로세스의 시작을 확인하지 못했습니다.");
            await Task.Delay(100).ConfigureAwait(false);
        }
    }

    private static void DeleteDownload(string file)
    {
        try { File.Delete(file); }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            AppLog.Write($"[업데이트] 임시 파일 삭제 실패 {ex.Message}");
        }
    }
}
