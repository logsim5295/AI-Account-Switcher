using System.Diagnostics;
using System.Drawing.Drawing2D;
using System.Drawing.Text;
using System.Runtime.InteropServices;
using Microsoft.Win32;

namespace AIAccountSwitcher;

/// <summary>알림 영역 아이콘과 패널. Codex · Claude · Claude Code 계정의 전환 · 등록 · 관리를 여기서 한다.</summary>
internal sealed partial class TrayApp : ApplicationContext
{
    private const string Title = "AI 계정 전환";
    private const string AppName = "AIAccountSwitcher";
    private const string ProductName = "AI Account Switcher";
    private const string RepoUrl = "https://github.com/logsim5295/AI-Account-Switcher";

    // 터미널 Claude Code 구역의 이름
    private const string CodeHeader = "Claude Code (터미널)";
    private const string RunKey = @"Software\Microsoft\Windows\CurrentVersion\Run";

    // 로그인 파일의 변화를 살피는 주기
    private const int SyncIntervalMs = 3000;
    private const int BalloonMs = 3000;

    // 알림 영역 아이콘 원본 크기. Windows 가 배율에 맞춰 줄여 쓴다.
    private const int IconSize = 32;

    // NotifyIcon 풍선말이 받는 최대 글자 수(127)보다 조금 짧게 자른다
    private const int TooltipMax = 120;

    // 창 닫기를 요청한 뒤 Codex 가 스스로 끝나기를 기다리는 시간
    private static readonly TimeSpan CloseGrace = TimeSpan.FromSeconds(5);

    // Claude 가 새 로그인의 쿠키를 디스크에 적기까지 걸리는 최대 시간. 그 전에 끄면 웹 로그인을 잃는다.
    private static readonly TimeSpan CookieCommitWait = TimeSpan.FromSeconds(35);
    private static readonly TimeSpan CookiePoll = TimeSpan.FromMilliseconds(500);

    // Claude 계정 정보를 묻는 데 실패했을 때 다시 묻기까지 쉬는 시간
    private static readonly TimeSpan ProfileRetry = TimeSpan.FromSeconds(30);

    // 계정 순서대로 돌려 쓰는 아이콘 바탕색
    private static readonly Color[] Palette =
    [
        Color.FromArgb(0x10, 0xA3, 0x7F), Color.FromArgb(0x3B, 0x82, 0xF6), Color.FromArgb(0xF5, 0x9E, 0x0B),
        Color.FromArgb(0xEF, 0x44, 0x44), Color.FromArgb(0x8B, 0x5C, 0xF6), Color.FromArgb(0xEC, 0x48, 0x99),
    ];

    private static readonly Color IdleColor = Color.FromArgb(0x6B, 0x72, 0x80);

    // 패널이 닫힌 뒤 이 시간 안의 아이콘 클릭은 닫으려던 클릭으로 본다
    private const int ReopenGuardMs = 250;

    // 사용률이 이 값을 넘으면 아이콘 막대를 경고색으로 그린다
    private const int WarnPercent = 90;
    private static readonly Color WarnColor = Color.FromArgb(0xFF, 0xE0, 0x4D);

    private readonly AccountStore _codex;
    private readonly UsageMonitor _codexUsage;
    private readonly ClaudeStore _claude;
    private readonly UsageMonitor _claudeUsage;
    private readonly ClaudeCodeStore _code;
    private readonly UsageMonitor _codeUsage;
    private readonly Func<BearerToken, Task<UsageResponse>> _claudeProfile;
    private readonly NotifyIcon _tray;
    private readonly PanelSettings _settings;
    private readonly Flyout _flyout;
    private readonly System.Windows.Forms.Timer _timer;
    private string? _iconKey;
    private bool _busy;
    private bool _refreshing;

    // 지난번에 본 Claude 로그인과, 새 로그인이 나타난 시각
    private string? _claudeUuid;
    private bool _claudeLooked;
    private DateTimeOffset? _claudeSignedInAt;
    private DateTimeOffset _profileAskedAt;
    private bool _profileAsking;

    // 지난번에 본 터미널 Claude Code 로그인의 지문
    private string? _codeStamp;
    private DateTimeOffset _codeAskedAt;
    private bool _codeAsking;

    public TrayApp(
        AccountStore codex, UsageMonitor codexUsage,
        ClaudeStore claude, UsageMonitor claudeUsage,
        ClaudeCodeStore code, UsageMonitor codeUsage, Func<BearerToken, Task<UsageResponse>> claudeProfile)
    {
        _codex = codex;
        _codexUsage = codexUsage;
        _claude = claude;
        _claudeUsage = claudeUsage;
        _code = code;
        _codeUsage = codeUsage;
        _claudeProfile = claudeProfile;

        _settings = new PanelSettings(Path.Combine(codex.DataDir, "settings.json"));
        _flyout = new Flyout(_settings);

        // 왼쪽 · 오른쪽 어느 쪽으로 눌러도 패널을 연다
        _tray = new NotifyIcon { Visible = true };
        _tray.MouseUp += (_, e) =>
        {
            if (e.Button is MouseButtons.Left or MouseButtons.Right)
                TogglePanel();
        };

        _timer = new System.Windows.Forms.Timer { Interval = SyncIntervalMs };
        _timer.Tick += (_, _) => OnTick();
        OnTick();
        _timer.Start();
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            _updateLifetime.Cancel();
            _updateLifetime.Dispose();
            _timer.Dispose();
            _tray.Visible = false;
            _tray.Icon?.Dispose();
            _tray.Dispose();
            _flyout.Dispose();
        }

        base.Dispose(disposing);
    }

    // ───────────── 패널 ─────────────

    internal Flyout Panel => _flyout;

    private void TogglePanel()
    {
        // 패널이 떠 있을 때 아이콘을 누르면 패널이 포커스를 잃어 먼저 닫힌다. 그 클릭으로 다시 열지 않는다.
        if (_flyout.Visible || Environment.TickCount64 - _flyout.HiddenAt < ReopenGuardMs)
            _flyout.Hide();
        else
            _flyout.ShowAt(MainPage, Cursor.Position);
    }

    /// <summary>첫 화면. 구역마다 계정 카드를 쌓는다. 계정도 로그인도 없는 구역은 뺀다.</summary>
    internal PanelPage MainPage()
    {
        var now = DateTimeOffset.Now;
        var items = new List<PanelItem>();

        // #01. Codex
        var (info, codexActive) = _codex.Current();
        if (_codex.Accounts.Count > 0 || info != null)
        {
            items.Add(new PanelHeading("Codex"));
            AddCards(items, "Codex", _codex.Accounts, codexActive, _codexUsage, now, SwitchCodexAsync, _codex.Rename, _codex.Remove);
            if (info != null && codexActive == null)
                items.Add(new PanelLogin(info.Label, Act(() => RegisterCodex(info))));
        }

        // #02. Claude 데스크톱 앱
        var (uuid, claudeActive) = _claude.Current();
        if (_claude.IsInstalled && (_claude.Accounts.Count > 0 || uuid != null))
        {
            items.Add(new PanelHeading("Claude"));
            AddCards(items, "Claude", _claude.Accounts, claudeActive, _claudeUsage, now, SwitchClaudeAsync, _claude.Rename, _claude.Remove);
            if (uuid != null && claudeActive == null)
                items.Add(new PanelLogin(Label(_claude, uuid), Act(() => RegisterSeen(_claude, uuid, "Claude 등록"))));
        }

        // #03. 터미널 Claude Code. 로그인 파일에는 계정 이름이 없어 서버에 물어야 안다. 토큰 기한이 지나면 물을 수 없다.
        var (login, codeUuid, codeActive) = _code.Current();
        if (_code.IsInstalled && (_code.Accounts.Count > 0 || login != null))
        {
            items.Add(new PanelHeading(CodeHeader));
            AddCards(items, "Claude Code", _code.Accounts, codeActive, _codeUsage, now, SwitchCodeAsync, _code.Rename, _code.Remove);
            if (login != null && codeUuid == null)
            {
                items.Add(new PanelNote(login.ExpiresAt <= now
                    ? "지금 로그인을 확인할 수 없습니다. 터미널에서 claude 를 한 번 실행해 주세요."
                    : "지금 로그인을 확인하는 중입니다..."));
            }
            else if (codeUuid != null && codeActive == null)
            {
                items.Add(new PanelLogin(Label(_code, codeUuid), Act(() => RegisterSeen(_code, codeUuid, "Claude Code 등록"))));
            }
        }

        if (items.Count == 0)
            items.Add(new PanelNote("등록한 계정이 없습니다. 아래에서 계정을 추가해 주세요."));

        if (_available != null && !_installing)
            items.Insert(0, UpdateRow());

        return new PanelPage(
            Title, false, items,
            [
                new PanelButton(Glyph.Refresh, "사용량 새로 고침", async () => await RefreshUsageAsync(force: true)),
                new PanelButton(Glyph.Settings, "설정", () => _flyout.Go(SettingsPage)),
            ],
            _installing ? "업데이트를 설치하는 중입니다..." : _busy ? "계정을 바꾸는 중입니다..." : null,
            UpdatedText(now),
            // 계정이 많아 카드를 스크롤해도 계정 추가는 패널 아래에 남는다
            [new PanelDivider(), new PanelRow(Glyph.Add, "계정 추가", Click: _busy ? null : () => _flyout.Go(AddPage))]);
    }

    // 계정 카드. 지금 쓰는 계정은 눌러도 할 일이 없어 누를 수 없게 둔다.
    private void AddCards(
        List<PanelItem> items, string app, IReadOnlyList<Account> accounts, Account? active, UsageMonitor usage, DateTimeOffset now,
        Func<Account, Task> onClick, Action<string, string> rename, Action<string> remove)
    {
        // 등록 순서로 카드 색을 정하고, 사용 중인 카드만 이 구역 맨 앞에 넣는다.
        var groupStart = items.Count;
        for (var i = 0; i < accounts.Count; i++)
        {
            var account = accounts[i];
            var isActive = account == active;
            var (bars, note) = UsageFormat.Bars(usage.Get(account.Id), now, usage.RetryAt(account.Id));
            var showEmail = !string.IsNullOrEmpty(account.Email) && !account.Name.Contains(account.Email, StringComparison.OrdinalIgnoreCase);
            var showPlan = !string.IsNullOrEmpty(account.Plan) && !account.Name.Contains($"({account.Plan})", StringComparison.OrdinalIgnoreCase);
            items.Insert(isActive ? groupStart : items.Count, new PanelCard(
                account.Name, showEmail ? account.Email : null, showPlan ? account.Plan : null, isActive,
                Palette[i % Palette.Length], bars, note,
                isActive ? null : Act(async () => await onClick(account)),
                _busy ? null : () => _flyout.Go(() => AccountPage(account, app, rename, remove))));
        }
    }

    /// <summary>계정 하나의 이름 바꾸기 · 삭제 화면.</summary>
    internal PanelPage AccountPage(Account account, string app, Action<string, string> rename, Action<string> remove) => new(
        account.Name, true,
        [
            new PanelHeading(string.IsNullOrEmpty(account.Email) ? app : $"{app} · {account.Email}"),
            new PanelRow(Glyph.Edit, "이름 바꾸기", Click: Act(() => Rename(account, rename))),
            new PanelRow(Glyph.Delete, "삭제", Click: Act(() => Remove(account, app, remove)), Danger: true),
        ],
        []);

    /// <summary>어느 서비스의 계정을 추가할지 고르는 화면.</summary>
    internal PanelPage AddPage()
    {
        var items = new List<PanelItem> { new PanelRow(Glyph.Add, "Codex", Click: Act(async () => await AddCodexAsync())) };
        if (_claude.IsInstalled)
            items.Add(new PanelRow(Glyph.Add, "Claude", "데스크톱 앱", Act(async () => await AddClaudeAsync())));
        if (_code.IsInstalled)
            items.Add(new PanelRow(Glyph.Add, "Claude Code", "터미널", Act(async () => await AddCodeAsync())));
        items.Add(new PanelNote("지금 로그인은 보관해 두고 로그인 화면을 엽니다. 새 계정으로 로그인하면 자동으로 등록됩니다."));
        return new PanelPage("계정 추가", true, items, []);
    }

    /// <summary>프로그램 설정과 버전 정보 화면.</summary>
    internal PanelPage SettingsPage()
    {
        var autoStart = IsAutoStart();
        var mode = _settings.Mode;
        var next = (ThemeMode)(((int)mode + 1) % Enum.GetValues<ThemeMode>().Length);
        return new PanelPage(
            "설정", true,
            [
                new PanelRow(Glyph.Start, "Windows 시작 시 실행", Click: () => Change(() => SetAutoStart(!autoStart)), Toggle: autoStart),
                new PanelRow(Glyph.Color, "화면 모드", ModeName(mode), () => Change(() => _settings.Mode = next)),
                new PanelRow(Glyph.Folder, "데이터 폴더 열기", Click: Close(() => Open(_codex.DataDir))),
                new PanelDivider(),
                new PanelRow(Glyph.Info, ProductName, $"버전 {AppVersion}"),
                new PanelRow(Glyph.Link, "GitHub 에서 보기", Click: Close(() => Open(RepoUrl))),
                UpdateRow(),
                new PanelRow(Glyph.Link, "릴리스 노트 및 직접 다운로드", Click: Close(() => Open($"{RepoUrl}/releases/latest"))),
                new PanelDivider(),
                new PanelRow(Glyph.Quit, "프로그램 종료", Click: _installing ? null : Close(ExitThread)),
            ],
            []);
    }

    private static string ModeName(ThemeMode mode) => mode switch
    {
        ThemeMode.Light => "밝게",
        ThemeMode.Dark => "어둡게",
        _ => "Windows 설정 따름",
    };

    // 계정을 바꾸는 동작. 패널을 닫고 실행한다. 다른 전환이 진행 중이면 누를 수 없게 null 을 준다.
    private Action? Act(Action action) => _busy ? null : Close(action);

    private Action Close(Action action) => () =>
    {
        _flyout.Hide();
        action();
    };

    // 설정을 바꾸고 패널을 그 값으로 다시 그린다
    private void Change(Action change)
    {
        change();
        _flyout.Reload();
    }

    // 사용량을 마지막으로 읽은 때
    private string? UpdatedText(DateTimeOffset now)
    {
        if (_refreshing)
            return "읽는 중...";

        var latest = new[] { (_codex.Accounts, _codexUsage), (_claude.Accounts, _claudeUsage), (_code.Accounts, _codeUsage) }
            .SelectMany(pair => pair.Item1.Select(account => pair.Item2.Get(account.Id)?.At))
            .Max();
        if (latest is not { } at)
            return null;

        // 다시 띄운 직후에는 보관해 둔 값이라 오래됐을 수 있다
        var minutes = (int)(now - at).TotalMinutes;
        return minutes < 1 ? "방금 갱신" : minutes < 60 ? $"{minutes}분 전 갱신" : $"{minutes / 60}시간 전 갱신";
    }

    // ───────────── 동작 ─────────────

    private async Task SwitchCodexAsync(Account target)
    {
        if (_codex.Current().Account == target)
            return;

        AppLog.Write($"[전환] 요청 대상={target.Name}");
        var done = await CodexSwapAsync(
            $"'{target.Name}' 계정으로 전환할까요?",
            () => _codex.Switch(target.Id),
            alwaysConfirm: false,
            alwaysLaunch: false);
        if (done)
        {
            AppLog.Write($"[전환] 완료 대상={target.Name}");
            Notify($"Codex 를 '{target.Name}' 계정으로 전환했습니다.");
        }
    }

    private async Task AddCodexAsync()
    {
        AppLog.Write("[추가] 요청");
        var done = await CodexSwapAsync(
            "지금 로그인은 보관해 두고 Codex 를 로그인 화면으로 엽니다.\n"
            + "Codex 에서 새 계정으로 로그인하면 자동으로 등록됩니다.\n\n계속할까요?",
            _codex.ClearLogin,
            alwaysConfirm: true,
            alwaysLaunch: true);
        if (done)
            Notify("Codex 에서 새 계정으로 로그인해 주세요. 로그인하면 자동으로 등록됩니다.");
    }

    /// <summary>Codex 를 닫고, 로그인 파일을 바꾸고, 필요하면 Codex 를 다시 켠다.</summary>
    private async Task<bool> CodexSwapAsync(string question, Action swap, bool alwaysConfirm, bool alwaysLaunch)
    {
        if (_busy)
            return false;

        // #01. Codex 가 켜져 있으면 닫아도 되는지 묻는다
        var procs = CodexProcesses.Find();
        var text = procs.Count == 0
            ? question
            : $"{CodexProcesses.Describe(procs)}이(가) 실행 중입니다.\n닫으면 진행 중이던 Codex 작업이 끊깁니다.\n\n{question}";
        if ((procs.Count > 0 || alwaysConfirm) && !Confirm(text))
        {
            AppLog.Write("[전환] 취소 사용자가 닫기를 거절");
            return false;
        }

        _busy = true;
        try
        {
            // #02. 켜져 있던 Codex 를 닫는다. 켜진 채로 바꾸면 Codex 가 옛 계정 값으로 덮어쓴다.
            var desktopWasRunning = procs.Any(p => p.Kind == CodexKind.DesktopApp);
            if (CodexProcesses.FindAppId(procs) is { } appId)
                _codex.CodexAppId = appId;
            if (procs.Count > 0)
            {
                AppLog.Write($"[전환] Codex 닫기 프로세스={procs.Count}");
                await Task.Run(() => CodexProcesses.CloseAll(procs, CloseGrace));
            }

            // #03. 로그인 파일을 바꾼다
            swap();

            // #04. 켜져 있었으면 다시 켠다
            if (desktopWasRunning || alwaysLaunch)
            {
                var launched = CodexProcesses.LaunchDesktop(_codex.CodexAppId ?? CodexProcesses.DefaultAppId);
                AppLog.Write($"[전환] Codex 다시 켜기 결과={launched}");
            }

            return true;
        }
        catch (Exception ex)
        {
            AppLog.Write($"[전환] 실패 {ex}");
            ShowError(ex.Message);
            return false;
        }
        finally
        {
            _busy = false;
            RefreshIcon();
        }
    }

    private void RegisterCodex(AuthInfo info)
    {
        var name = Prompt("계정 등록", "이 계정을 부를 이름을 적어 주세요.", info.Label);
        if (name == null)
            return;

        try
        {
            var account = _codex.RegisterCurrent(name);
            AppLog.Write($"[등록] 완료 이름={account.Name}");
            RefreshIcon();
        }
        catch (Exception ex)
        {
            AppLog.Write($"[등록] 실패 {ex}");
            ShowError(ex.Message);
        }
    }

    private void Rename(Account account, Action<string, string> rename)
    {
        var name = Prompt("이름 바꾸기", "새 이름을 적어 주세요.", account.Name);
        if (name == null)
            return;

        rename(account.Id, name);
        RefreshIcon();
    }

    private void Remove(Account account, string app, Action<string> remove)
    {
        var text = $"'{account.Name}' 계정의 보관된 로그인 정보를 지웁니다.\n"
                   + $"{app} 에 지금 로그인된 상태는 그대로 둡니다.\n\n지울까요?";
        if (!Confirm(text))
            return;

        try
        {
            remove(account.Id);
            AppLog.Write($"[삭제] 완료 대상={app} 이름={account.Name}");
            RefreshIcon();
        }
        catch (Exception ex)
        {
            AppLog.Write($"[삭제] 실패 {ex}");
            ShowError(ex.Message);
        }
    }

    // ───────────── Claude 동작 ─────────────

    private async Task SwitchClaudeAsync(Account target)
    {
        if (_claude.Current().Account == target)
            return;

        AppLog.Write($"[Claude 전환] 요청 대상={target.Name}");
        var done = await ClaudeSwapAsync(
            $"'{target.Name}' 계정으로 전환할까요?",
            () => _claude.PrepareSwitch(target.Id),
            closed => _claude.Switch(target.Id, closed),
            alwaysConfirm: false,
            alwaysLaunch: false);
        if (done)
        {
            AppLog.Write($"[Claude 전환] 완료 대상={target.Name}");
            Notify($"Claude 를 '{target.Name}' 계정으로 전환했습니다.");
        }
    }

    private async Task AddClaudeAsync()
    {
        AppLog.Write("[Claude 추가] 요청");
        var done = await ClaudeSwapAsync(
            "지금 로그인은 보관해 두고 Claude 를 로그인 화면으로 엽니다.\n"
            + "Claude 에서 새 계정으로 로그인하면 자동으로 등록됩니다.\n\n"
            + "Claude 메뉴의 로그아웃은 쓰지 마세요. 보관해 둔 로그인까지 못 쓰게 됩니다.\n\n계속할까요?",
            _claude.PrepareChange,
            _claude.ClearLogin,
            alwaysConfirm: true,
            alwaysLaunch: true);
        if (done)
            Notify("Claude 에서 새 계정으로 로그인해 주세요. 로그인하면 자동으로 등록됩니다.");
    }

    /// <summary>Claude 를 끝내고, 로그인 파일을 바꾸고, 필요하면 Claude 를 다시 켠다.</summary>
    private async Task<bool> ClaudeSwapAsync(
        string question, Action prepare, Action<Func<bool>> swap, bool alwaysConfirm, bool alwaysLaunch)
    {
        if (_busy)
            return false;

        // #01. Claude 를 끄기 전에 가릴 수 있는 것은 미리 가린다. 안 될 전환 때문에 Claude 를 껐다 켜지 않는다.
        try
        {
            prepare();
        }
        catch (Exception ex)
        {
            AppLog.Write($"[Claude 전환] 시작 전 그만둠 {ex.Message}");
            ShowError(ex.Message);
            return false;
        }

        // #02. Claude 가 켜져 있으면 닫아도 되는지 묻는다
        var running = RememberClaudeApp();
        var text = running
            ? $"Claude 데스크톱 앱이 실행 중입니다.\n닫으면 진행 중이던 대화와 작업이 멈춥니다.\n\n{question}"
            : question;
        if ((running || alwaysConfirm) && !Confirm(text))
        {
            AppLog.Write("[Claude 전환] 취소 사용자가 닫기를 거절");
            return false;
        }

        _busy = true;
        try
        {
            // #03. 방금 한 로그인이 디스크에 적히기를 기다렸다가 Claude 를 끝낸다
            if (running)
            {
                var signedInAt = _claudeSignedInAt;
                AppLog.Write("[Claude 전환] Claude 끝내기");
                await Task.Run(() =>
                {
                    WaitCookiesSaved(signedInAt);
                    ClaudeProcesses.Quit();
                });
            }

            _claudeSignedInAt = null;

            // #04. 로그인 파일을 바꾼다
            Exception? failure = null;
            try
            {
                swap(() => !ClaudeProcesses.IsRunning());
            }
            catch (Exception ex)
            {
                failure = ex;
            }

            // #05. 켜져 있었으면 다시 켠다. 파일을 되돌리지 못한 경우만 켜지 않는다.
            if ((running || alwaysLaunch) && failure is not ClaudeBrokenException)
            {
                var (exe, appId) = _claude.App;
                var launched = ClaudeProcesses.Launch(exe, appId);
                AppLog.Write($"[Claude 전환] Claude 다시 켜기 결과={launched}");
                if (!launched && failure == null)
                    Notify("Claude 를 다시 켜지 못했습니다. 직접 켜 주세요.");
            }

            if (failure == null)
                return true;

            AppLog.Write($"[Claude 전환] 실패 {failure}");
            ShowError(failure.Message);
            return false;
        }
        catch (Exception ex)
        {
            AppLog.Write($"[Claude 전환] 실패 {ex}");
            ShowError(ex.Message);
            return false;
        }
        finally
        {
            _busy = false;
            RefreshIcon();
        }
    }

    // 켜져 있는 Claude 의 실행 파일과 실행 ID 를 적어 둔다. 켜져 있으면 true.
    private bool RememberClaudeApp()
    {
        var procs = ClaudeProcesses.Find();
        if (procs.Count > 0)
            _claude.RememberApp(procs[0].Path, ClaudeProcesses.FindAppId(procs));
        foreach (var proc in procs)
            proc.Process.Dispose();
        return procs.Count > 0;
    }

    // Claude 는 쿠키를 얼마간 모았다가 디스크에 적는다. 로그인 직후에 끄면 그 로그인의 쿠키가 빠진다.
    private static void WaitCookiesSaved(DateTimeOffset? signedInAt)
    {
        if (signedInAt is not { } since || ClaudeFiles.Find() is not { } files)
            return;

        var cookies = files.CookiePaths[0];
        while (DateTimeOffset.Now - since < CookieCommitWait && ClaudeProcesses.IsRunning())
        {
            if (File.Exists(cookies) && File.GetLastWriteTimeUtc(cookies) > since.UtcDateTime)
                return;
            Thread.Sleep(CookiePoll);
        }
    }

    // 지금 로그인한 Claude · Claude Code 계정을 이름을 물어 등록한다
    private void RegisterSeen(ClaudeAccountList store, string uuid, string logTag)
    {
        var name = Prompt("계정 등록", "이 계정을 부를 이름을 적어 주세요.", Label(store, uuid));
        if (name == null)
            return;

        try
        {
            var account = store.Register(uuid, Seen(store, uuid), name);
            AppLog.Write($"[{logTag}] 완료 이름={account.Name}");
            RefreshIcon();
        }
        catch (Exception ex)
        {
            AppLog.Write($"[{logTag}] 실패 {ex}");
            ShowError(ex.Message);
        }
    }

    private static ClaudeProfile? Seen(ClaudeAccountList store, string uuid) => store.SeenProfile?.Uuid == uuid ? store.SeenProfile : null;

    private static string Label(ClaudeAccountList store, string uuid) =>
        Seen(store, uuid) is { } seen ? seen.Email ?? seen.Name ?? "Claude 계정" : "Claude 계정";

    private ClaudeProfile? SeenClaude(string uuid) => Seen(_claude, uuid);

    /// <summary>Claude 의 로그인이 바뀌었는지 살핀다. 추가 대기 중이면 새 로그인을 등록한다.</summary>
    private void WatchClaude()
    {
        var (uuid, account) = _claude.Current();

        // #01. 새 로그인이 나타난 때를 적어 둔다
        if (uuid != _claudeUuid)
        {
            if (_claudeLooked && uuid != null)
                _claudeSignedInAt = DateTimeOffset.Now;
            _claudeUuid = uuid;
        }

        _claudeLooked = true;
        if (uuid == null)
            return;

        // #02. 추가 대기 중이면 등록한다. 누구인지 아직 모르면 서버에 묻는다.
        if (account != null && _claude.PendingAdd)
        {
            _claude.PendingAdd = false;
            AppLog.Write($"[Claude 추가] 이미 등록된 계정으로 로그인 이름={account.Name}");
            Notify($"이미 등록된 계정입니다: {account.Name}");
        }
        else if (account == null && _claude.PendingAdd && SeenClaude(uuid) is { } seen)
        {
            _claude.PendingAdd = false;
            var added = _claude.Register(uuid, seen);
            AppLog.Write($"[Claude 추가] 새 계정 등록 이름={added.Name}");
            Notify($"새 Claude 계정을 등록했습니다: {added.Name}");
        }
        else if (SeenClaude(uuid) == null)
        {
            _ = AskClaudeProfileAsync(uuid);
        }
    }

    private async Task AskClaudeProfileAsync(string uuid)
    {
        var now = DateTimeOffset.Now;
        if (_profileAsking || now - _profileAskedAt < ProfileRetry)
            return;

        _profileAskedAt = now;
        if (_claude.LiveBearer(uuid) is not { } bearer || bearer.ExpiresAt <= now)
            return;

        _profileAsking = true;
        try
        {
            var response = await _claudeProfile(bearer);
            var profile = response is { Status: 200, Body: not null } ? ClaudeProfile.Parse(response.Body) : null;
            if (profile == null || profile.Uuid != uuid)
            {
                AppLog.Write($"[Claude 계정] 정보 조회 실패 응답={response.Status}");
                return;
            }

            // 등록은 다음 차례의 WatchClaude 가 한다
            _claude.SeenProfile = profile;
            _claude.UpdateProfile(profile);
            AppLog.Write($"[Claude 계정] 정보 조회 완료 요금제={profile.Plan}");
        }
        catch (Exception ex)
        {
            AppLog.Write($"[Claude 계정] 정보 조회 실패 {ex}");
        }
        finally
        {
            _profileAsking = false;
        }
    }

    // ───────────── Claude Code 동작 ─────────────

    private async Task SwitchCodeAsync(Account target)
    {
        if (_code.Current().Account == target)
            return;

        AppLog.Write($"[Claude Code 전환] 요청 대상={target.Name}");
        var done = await CodeSwapAsync(
            $"'{target.Name}' 계정으로 전환할까요?",
            () => _code.PrepareSwitch(target.Id),
            closed => _code.Switch(target.Id, closed),
            alwaysConfirm: false);
        if (done)
        {
            AppLog.Write($"[Claude Code 전환] 완료 대상={target.Name}");
            Notify($"터미널 Claude Code 를 '{target.Name}' 계정으로 전환했습니다.");
        }
    }

    private async Task AddCodeAsync()
    {
        AppLog.Write("[Claude Code 추가] 요청");
        var done = await CodeSwapAsync(
            "지금 로그인은 보관해 두고, 터미널을 열어 로그인을 시작합니다.\n"
            + "새 계정으로 로그인하면 자동으로 등록됩니다.\n\n"
            + "Claude Code 의 /logout 은 쓰지 마세요. 보관해 둔 로그인까지 못 쓰게 될 수 있습니다.\n\n계속할까요?",
            _code.PrepareChange,
            _code.ClearLogin,
            alwaysConfirm: true);
        if (!done)
            return;

        var opened = OpenCodeLogin();
        AppLog.Write($"[Claude Code 추가] 로그인 터미널 열기 결과={opened}");
        Notify(opened
            ? "열린 터미널에서 새 계정으로 로그인해 주세요. 로그인하면 자동으로 등록됩니다."
            : "터미널에서 claude 를 실행해 새 계정으로 로그인해 주세요. 로그인하면 자동으로 등록됩니다.");
    }

    /// <summary>터미널 Claude Code 를 끝내고 로그인 항목을 바꾼다. 터미널 프로그램이라 다시 켜지는 않는다.</summary>
    private async Task<bool> CodeSwapAsync(string question, Action prepare, Action<Func<bool>> swap, bool alwaysConfirm)
    {
        if (_busy)
            return false;

        // #01. 안 될 전환 때문에 Claude Code 를 끄지 않게 미리 가린다
        try
        {
            prepare();
        }
        catch (Exception ex)
        {
            AppLog.Write($"[Claude Code 전환] 시작 전 그만둠 {ex.Message}");
            ShowError(ex.Message);
            return false;
        }

        // #02. 켜져 있으면 닫아도 되는지 묻는다
        var procs = ClaudeProcesses.FindTerminal();
        var text = procs.Count == 0
            ? question
            : $"Claude Code 가 {procs.Count}개 실행 중입니다(터미널 · 편집기 확장).\n"
              + $"닫으면 진행 중이던 작업이 끊깁니다. 대화는 claude --resume 으로 이어 갈 수 있습니다.\n\n{question}";
        if ((procs.Count > 0 || alwaysConfirm) && !Confirm(text))
        {
            foreach (var process in procs)
                process.Dispose();
            AppLog.Write("[Claude Code 전환] 취소 사용자가 닫기를 거절");
            return false;
        }

        _busy = true;
        try
        {
            // #03. 켜진 채로 바꾸면 Claude Code 가 토큰을 새로 받으면서 옛 계정 값으로 덮어쓴다
            if (procs.Count > 0)
            {
                AppLog.Write($"[Claude Code 전환] Claude Code 끝내기 프로세스={procs.Count}");
                await Task.Run(() => ClaudeProcesses.KillTerminal(procs));
            }

            // #04. 로그인 항목을 바꾼다
            swap(() => !ClaudeProcesses.IsTerminalRunning());
            return true;
        }
        catch (Exception ex)
        {
            AppLog.Write($"[Claude Code 전환] 실패 {ex}");
            ShowError(ex.Message);
            return false;
        }
        finally
        {
            _busy = false;
            RefreshIcon();
        }
    }

    // 새 터미널 창에서 Claude Code 의 로그인을 시작한다
    private static bool OpenCodeLogin()
    {
        try
        {
            var home = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
            using var started = Process.Start(
                new ProcessStartInfo("cmd.exe", "/k claude auth login") { UseShellExecute = true, WorkingDirectory = home });
            return started != null;
        }
        catch (Exception ex) when (ex is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            return false;
        }
    }

    /// <summary>터미널 Claude Code 의 로그인이 누구 것인지 확인한다. 추가 대기 중이면 새 로그인을 등록한다.</summary>
    private void WatchCode()
    {
        var (login, uuid, account) = _code.Current();

        // #01. 로그인이 바뀌면 기다리지 않고 바로 누구인지 묻는다
        if (login?.Stamp != _codeStamp)
        {
            _codeStamp = login?.Stamp;
            _codeAskedAt = default;
        }

        if (login == null)
            return;
        if (uuid == null)
        {
            _ = AskCodeProfileAsync(login);
            return;
        }

        // #02. 추가 대기 중이면 등록한다
        if (!_code.PendingAdd)
            return;

        _code.PendingAdd = false;
        if (account != null)
        {
            AppLog.Write($"[Claude Code 추가] 이미 등록된 계정으로 로그인 이름={account.Name}");
            Notify($"이미 등록된 계정입니다: {account.Name}");
        }
        else
        {
            var added = _code.Register(uuid, Seen(_code, uuid));
            AppLog.Write($"[Claude Code 추가] 새 계정 등록 이름={added.Name}");
            Notify($"새 Claude Code 계정을 등록했습니다: {added.Name}");
        }
    }

    private async Task AskCodeProfileAsync(ClaudeCodeLogin login)
    {
        var now = DateTimeOffset.Now;
        if (_codeAsking || now - _codeAskedAt < ProfileRetry)
            return;

        _codeAskedAt = now;
        if (login.Bearer is not { } bearer || bearer.ExpiresAt <= now)
            return;

        _codeAsking = true;
        try
        {
            var response = await _claudeProfile(bearer);
            var profile = response is { Status: 200, Body: not null } ? ClaudeProfile.Parse(response.Body) : null;
            if (profile == null)
            {
                AppLog.Write($"[Claude Code 계정] 확인 실패 응답={response.Status}");
                return;
            }

            // 등록은 다음 차례의 WatchCode 가 한다
            _code.Identify(login.Stamp, profile);
            AppLog.Write($"[Claude Code 계정] 확인 완료 요금제={profile.Plan}");
        }
        catch (Exception ex)
        {
            AppLog.Write($"[Claude Code 계정] 확인 실패 {ex}");
        }
        finally
        {
            _codeAsking = false;
        }
    }

    // ───────────── 주기 ─────────────

    private void OnTick()
    {
        if (_busy)
            return;

        var result = _codex.Sync();
        if (result is { Event: SyncEvent.Added, Account: not null })
        {
            AppLog.Write($"[추가] 새 계정 등록 이름={result.Account.Name}");
            Notify($"새 Codex 계정을 등록했습니다: {result.Account.Name}");
        }
        else if (result is { Event: SyncEvent.AlreadyRegistered, Account: not null })
        {
            AppLog.Write($"[추가] 이미 등록된 계정으로 로그인 이름={result.Account.Name}");
            Notify($"이미 등록된 계정입니다: {result.Account.Name}");
        }

        WatchClaude();
        WatchCode();
        RefreshIcon();
        _ = RefreshUsageAsync(force: false);
    }

    private async Task RefreshUsageAsync(bool force)
    {
        // 직접 누른 새로 고침은 패널에 읽는 중이라고 알린다
        if (force)
        {
            _refreshing = true;
            _flyout.Reload();
        }

        try
        {
            var changed = await _codexUsage.RefreshAsync(_codex.Current().Account?.Id, force);
            changed |= await _claudeUsage.RefreshAsync(_claude.Current().Account?.Id, force);
            changed |= await _codeUsage.RefreshAsync(_code.Current().Account?.Id, force);
            if (changed)
                RefreshIcon();
        }
        catch (Exception ex)
        {
            AppLog.Write($"[사용량] 실패 {ex}");
        }
        finally
        {
            if (force)
            {
                _refreshing = false;
                _flyout.Reload();
            }
        }
    }

    // ───────────── 아이콘 ─────────────

    private void RefreshIcon()
    {
        // 패널이 떠 있으면 같은 값으로 다시 그린다
        _flyout.Reload();

        var now = DateTimeOffset.Now;
        var (info, codexActive) = _codex.Current();
        var (uuid, claudeActive) = _claude.Current();
        var (codeLogin, _, codeActive) = _code.Current();

        // #01. 아이콘은 Codex, Claude, Claude Code 순서로 처음 나오는 지금 계정을 그린다
        (Account? active, IReadOnlyList<Account> accounts, UsageMonitor monitor) =
            codexActive != null ? (codexActive, _codex.Accounts, _codexUsage)
            : claudeActive != null ? (claudeActive, _claude.Accounts, _claudeUsage)
            : codeActive != null ? (codeActive, _code.Accounts, _codeUsage)
            : (null, _codex.Accounts, _codexUsage);
        var index = active == null ? -1 : accounts.ToList().IndexOf(active);
        var letter = active != null ? FirstLetter(active.Name) : info != null || uuid != null || codeLogin != null ? "?" : "-";

        // 5시간 창이 없으면 주간 창을 막대로 그린다
        var snapshot = active == null ? null : monitor.Get(active.Id);
        var window = snapshot?.Primary ?? snapshot?.Secondary;
        int? percent = window == null ? null : UsageFormat.Percent(window, now);

        // #02. 풍선말은 서비스마다 계정과 사용량을 적는다. 길면 초기화 시각을, 그래도 길면 사용량을 뺀다.
        var services = new List<(string Title, Account? Active, UsageMonitor Usage)>
        {
            (codexActive != null ? $"Codex: {codexActive.Name}"
                : info != null ? $"Codex: {info.Label} (등록 안 됨)"
                : "Codex: 로그인 없음", codexActive, _codexUsage),
        };
        if (_claude.IsInstalled)
        {
            services.Add((claudeActive != null ? $"Claude: {claudeActive.Name}"
                : uuid != null ? $"Claude: {Label(_claude, uuid)} (등록 안 됨)"
                : "Claude: 로그인 없음", claudeActive, _claudeUsage));
        }

        if (_code.IsInstalled)
        {
            services.Add((codeActive != null ? $"Claude Code: {codeActive.Name}"
                : codeLogin != null ? "Claude Code: 등록 안 됨"
                : "Claude Code: 로그인 없음", codeActive, _codeUsage));
        }

        var tip = Tooltip(services, now, withUsage: true, withReset: true);
        if (tip.Length > TooltipMax)
            tip = Tooltip(services, now, withUsage: true, withReset: false);
        if (tip.Length > TooltipMax)
            tip = Tooltip(services, now, withUsage: false, withReset: false);
        if (tip.Length > TooltipMax)
            tip = tip[..TooltipMax];

        var key = $"{active?.Id}|{index}|{letter}|{percent}|{tip}";
        if (key == _iconKey)
            return;

        _iconKey = key;
        var old = _tray.Icon;
        _tray.Icon = MakeIcon(letter, index < 0 ? IdleColor : Palette[index % Palette.Length], percent);
        old?.Dispose();
        _tray.Text = tip;
    }

    internal static string Tooltip(
        IReadOnlyList<(string Title, Account? Active, UsageMonitor Usage)> services, DateTimeOffset now, bool withUsage, bool withReset)
    {
        var lines = new List<string>();
        foreach (var (title, active, usage) in services)
        {
            lines.Add(title);
            if (withUsage && active != null && UsageFormat.Describe(usage.Get(active.Id), now, withReset) is { } used)
                lines.Add(used);
        }

        return string.Join("\n", lines);
    }

    private static string FirstLetter(string name)
    {
        var trimmed = name.Trim();
        return trimmed.Length == 0 ? "?" : char.ToUpperInvariant(trimmed[0]).ToString();
    }

    // 바탕색 둥근 네모에 계정 이름 첫 글자를 그린다. 사용률이 있으면 아래에 막대로 채운다.
    private static Icon MakeIcon(string letter, Color back, int? percent)
    {
        using var bitmap = new Bitmap(IconSize, IconSize);
        using (var g = Graphics.FromImage(bitmap))
        {
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.AntiAliasGridFit;
            g.Clear(Color.Transparent);

            const int radius = 8;
            var rect = new Rectangle(1, 1, IconSize - 2, IconSize - 2);
            using var path = new GraphicsPath();
            path.AddArc(rect.Left, rect.Top, radius * 2, radius * 2, 180, 90);
            path.AddArc(rect.Right - radius * 2, rect.Top, radius * 2, radius * 2, 270, 90);
            path.AddArc(rect.Right - radius * 2, rect.Bottom - radius * 2, radius * 2, radius * 2, 0, 90);
            path.AddArc(rect.Left, rect.Bottom - radius * 2, radius * 2, radius * 2, 90, 90);
            path.CloseFigure();
            using var brush = new SolidBrush(back);
            g.FillPath(brush, path);

            // 막대가 있으면 글자를 그만큼 위로 올린다
            const int barHeight = 6;
            const int barMargin = 4;
            var textHeight = percent == null ? IconSize : IconSize - barHeight - 1;
            using var font = new Font("Segoe UI", percent == null ? 19 : 17, FontStyle.Bold, GraphicsUnit.Pixel);
            using var format = new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center };
            g.DrawString(letter, font, Brushes.White, new RectangleF(0, 0, IconSize, textHeight), format);

            if (percent is { } used)
            {
                var track = new Rectangle(barMargin, IconSize - barHeight - 3, IconSize - barMargin * 2, barHeight);
                using var trackBrush = new SolidBrush(Color.FromArgb(110, Color.Black));
                g.FillRectangle(trackBrush, track);
                var fill = track with { Width = (int)Math.Round(track.Width * used / 100.0) };
                using var fillBrush = new SolidBrush(used >= WarnPercent ? WarnColor : Color.White);
                g.FillRectangle(fillBrush, fill);
            }
        }

        var handle = bitmap.GetHicon();
        try
        {
            using var temp = Icon.FromHandle(handle);
            return (Icon)temp.Clone();
        }
        finally
        {
            DestroyIcon(handle);
        }
    }

    // ───────────── 창 · 설정 ─────────────

    private void Notify(string text)
    {
        _updateBalloon = false;
        _tray.ShowBalloonTip(BalloonMs, Title, text, ToolTipIcon.Info);
    }

    // 트레이 프로그램은 주 창이 없어 메시지 창이 뒤에 깔린다. 맨 위 창을 주인으로 삼는다.
    private static bool Confirm(string text)
    {
        using var owner = new Form { TopMost = true };
        return MessageBox.Show(owner, text, Title, MessageBoxButtons.YesNo, MessageBoxIcon.Question) == DialogResult.Yes;
    }

    private static void ShowError(string text)
    {
        using var owner = new Form { TopMost = true };
        MessageBox.Show(owner, text, Title, MessageBoxButtons.OK, MessageBoxIcon.Error);
    }

    private static string? Prompt(string caption, string label, string value)
    {
        using var form = new Form
        {
            Text = caption,
            Font = SystemFonts.MessageBoxFont,
            FormBorderStyle = FormBorderStyle.FixedDialog,
            StartPosition = FormStartPosition.CenterScreen,
            MinimizeBox = false,
            MaximizeBox = false,
            ShowInTaskbar = false,
            TopMost = true,
            AutoSize = true,
            AutoSizeMode = AutoSizeMode.GrowAndShrink,
            Padding = new Padding(12),
        };

        // 글꼴 크기에 맞춰 스스로 커지는 배치라 화면 배율을 따로 계산하지 않는다
        var layout = new TableLayoutPanel { AutoSize = true, AutoSizeMode = AutoSizeMode.GrowAndShrink, ColumnCount = 1 };
        var text = new Label { Text = label, AutoSize = true, Margin = new Padding(3, 3, 3, 8) };
        var box = new TextBox { Text = value, Anchor = AnchorStyles.Left | AnchorStyles.Right };
        box.MinimumSize = new Size(TextRenderer.MeasureText(new string('M', 28), form.Font).Width, 0);

        var buttons = new FlowLayoutPanel
        {
            AutoSize = true,
            AutoSizeMode = AutoSizeMode.GrowAndShrink,
            FlowDirection = FlowDirection.RightToLeft,
            Anchor = AnchorStyles.Right,
            Margin = new Padding(0, 10, 0, 0),
        };
        var cancel = new Button { Text = "취소", DialogResult = DialogResult.Cancel, AutoSize = true };
        var ok = new Button { Text = "확인", DialogResult = DialogResult.OK, AutoSize = true };
        buttons.Controls.Add(cancel);
        buttons.Controls.Add(ok);

        layout.Controls.Add(text);
        layout.Controls.Add(box);
        layout.Controls.Add(buttons);
        form.Controls.Add(layout);
        form.AcceptButton = ok;
        form.CancelButton = cancel;

        var name = form.ShowDialog() == DialogResult.OK ? box.Text.Trim() : "";
        return name.Length > 0 ? name : null;
    }

    // 실제 앱의 진입점에서만 호출한다. 패널을 생성하는 테스트가 시작 프로그램을 바꾸면 안 된다.
    internal void InitializeAutoStart()
    {
        try
        {
            if (!ShouldRegisterAutoStart(_settings.AutoStartSet, AutoStartCommand(), Environment.ProcessPath))
                return;

            SetAutoStart(true);
            if (!_settings.AutoStartSet)
                _settings.AutoStartSet = true;
        }
        catch (Exception ex) when (ex is System.Security.SecurityException or UnauthorizedAccessException or IOException)
        {
            AppLog.Write($"[설정] Windows 시작 시 실행 기본 등록 실패 {ex.Message}");
        }
    }

    // 처음에는 켜고, 이후에는 등록된 경로만 갱신한다. 사용자가 등록을 해제한 경우는 그대로 둔다.
    internal static bool ShouldRegisterAutoStart(bool initialized, string? command, string? path)
    {
        if (string.IsNullOrEmpty(path))
            return false;
        if (!initialized)
            return true;
        return !string.IsNullOrWhiteSpace(command) && !MatchesAutoStartPath(command, path);
    }

    private static bool MatchesAutoStartPath(string? command, string? path) =>
        !string.IsNullOrEmpty(path) && string.Equals(command?.Trim().Trim('"'), path, StringComparison.OrdinalIgnoreCase);

    private static string? AutoStartCommand()
    {
        using var key = Registry.CurrentUser.OpenSubKey(RunKey);
        return key?.GetValue(AppName) as string;
    }

    private static bool IsAutoStart() => MatchesAutoStartPath(AutoStartCommand(), Environment.ProcessPath);

    private static void SetAutoStart(bool on)
    {
        using var key = Registry.CurrentUser.CreateSubKey(RunKey);
        if (on)
            key.SetValue(AppName, $"\"{Environment.ProcessPath}\"");
        else
            key.DeleteValue(AppName, throwOnMissingValue: false);
        AppLog.Write($"[설정] Windows 시작 시 실행={on}");
    }

    private static void Open(string target)
    {
        try
        {
            using var started = Process.Start(new ProcessStartInfo(target) { UseShellExecute = true });
        }
        catch (Exception ex) when (ex is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            AppLog.Write($"[열기] 실패 {ex.Message}");
        }
    }

    /// <summary>세 자리 버전(예: 1.2.0).</summary>
    internal static string AppVersion => typeof(TrayApp).Assembly.GetName().Version?.ToString(3) ?? "?";

    [DllImport("user32.dll")]
    private static extern bool DestroyIcon(IntPtr handle);
}
