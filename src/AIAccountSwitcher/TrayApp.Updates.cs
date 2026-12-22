namespace AIAccountSwitcher;

internal sealed partial class TrayApp
{
    private readonly CancellationTokenSource _updateLifetime = new();
    private AppUpdate? _available;
    private bool _checking;
    private bool _updateBalloon;
    private bool _installing;
    private bool _askingUpdate;

    internal void StartUpdateCheck()
    {
        _tray.BalloonTipClicked += async (_, _) =>
        {
            if (_updateBalloon)
                await OfferUpdateAsync();
        };
        _ = CheckUpdatesAsync(manual: false);
    }

    private PanelRow UpdateRow()
    {
        if (_installing)
            return new PanelRow(Glyph.Download, "업데이트 설치 중...");
        if (_checking)
            return new PanelRow(Glyph.Refresh, "업데이트 확인 중...");
        if (_available is { } update)
            return new PanelRow(Glyph.Download, "지금 업데이트", $"v{update.Version}", Act(async () => await OfferUpdateAsync()));
        return new PanelRow(Glyph.Refresh, "업데이트 확인", Click: Act(async () => await CheckUpdatesAsync(manual: true)));
    }

    private async Task CheckUpdatesAsync(bool manual)
    {
        if (_checking || _installing)
            return;

        _checking = true;
        var token = _updateLifetime.Token;
        try
        {
            var current = Version.Parse(AppVersion);
            try
            {
                _available = await UpdateClient.GitHub.CheckAsync(current, token);
            }
            catch (Exception ex) when (!manual && !token.IsCancellationRequested &&
                ex is HttpRequestException { StatusCode: null } or OperationCanceledException)
            {
                // Windows 로그인 직후 네트워크 연결이 늦을 수 있다.
                await Task.Delay(TimeSpan.FromSeconds(30), token);
                _available = await UpdateClient.GitHub.CheckAsync(current, token);
            }
            if (token.IsCancellationRequested)
                return;
            if (_available != null && !manual)
            {
                _updateBalloon = true;
                _tray.ShowBalloonTip(10000, $"{ProductName} v{_available.Version} 출시",
                    "알림을 클릭하면 업데이트 여부를 선택할 수 있습니다.", ToolTipIcon.Info);
            }
            else if (_available == null && manual)
            {
                using var owner = new Form { TopMost = true };
                MessageBox.Show(owner, $"최신 버전(v{AppVersion})을 사용하고 있습니다.", Title);
            }
        }
        catch (Exception ex)
        {
            if (token.IsCancellationRequested)
                return;
            AppLog.Write($"[업데이트] 확인 실패 {ex.Message}");
            if (manual)
                ShowError("업데이트를 확인할 수 없습니다. 잠시 후 다시 시도하거나 설정에서 릴리스 노트를 열어 주세요.");
            return;
        }
        finally
        {
            _checking = false;
            if (!token.IsCancellationRequested)
                _flyout.Reload();
        }

        if (manual && _available != null)
            await OfferUpdateAsync();
    }

    private async Task OfferUpdateAsync()
    {
        if (_available is not { } update || _busy || _askingUpdate || _updateLifetime.IsCancellationRequested)
            return;

        _updateBalloon = false;
        _askingUpdate = true;
        try
        {
            _flyout.Hide();
            using var owner = new Form { TopMost = true };
            var question = $"v{AppVersion}에서 v{update.Version}으로 업데이트할까요?\n\n" +
                $"GitHub에서 {update.Size / 1048576.0:F1} MB를 내려받아 검증한 뒤 이 프로그램만 다시 시작합니다.\n" +
                "나중에 설정에서도 업데이트할 수 있습니다.";
            if (MessageBox.Show(owner, question, $"{ProductName} 업데이트", MessageBoxButtons.YesNo,
                    MessageBoxIcon.Question, MessageBoxDefaultButton.Button2) != DialogResult.Yes)
                return;
        }
        finally
        {
            _askingUpdate = false;
        }

        if (_busy || _updateLifetime.IsCancellationRequested)
            return;
        _busy = _installing = true;
        _flyout.Reload();
        try
        {
            Notify($"v{update.Version}을 내려받고 있습니다. 설치 후 자동으로 다시 시작합니다.");
            await UpdateInstaller.InstallAsync(UpdateClient.GitHub, update, _updateLifetime.Token);
        }
        catch (Exception ex)
        {
            _busy = _installing = false;
            _available = null;
            if (!_updateLifetime.IsCancellationRequested)
            {
                AppLog.Write($"[업데이트] 설치 실패 {ex.Message}");
                _flyout.Reload();
                ShowError("업데이트하지 못했습니다. 설정에서 다시 확인하거나 직접 다운로드해 주세요.\n\n" + ex.Message);
            }
            return;
        }
        AppLog.Write($"[업데이트] v{update.Version} 설치를 위해 종료");
        ExitThread();
    }
}
