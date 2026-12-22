using System.Drawing;
using System.Globalization;
using System.Text;
using Xunit;

namespace AIAccountSwitcher.Tests;

/// <summary>가짜 응답과 가짜 시계만 쓴다. 서버에 묻지 않는다.</summary>
public sealed class UsageTests : IDisposable
{
    private static readonly DateTimeOffset Start = new(2026, 12, 18, 10, 0, 0, TimeSpan.FromHours(9));

    private readonly string _root = Path.Combine(Path.GetTempPath(), "ai-account-switcher-tests", Guid.NewGuid().ToString("N"));
    private readonly string _codexHome;
    private readonly AccountStore _store;
    private readonly List<BearerToken> _calls = [];
    private DateTimeOffset _now = Start;
    private UsageResponse _response = Ok(42, 17);

    public UsageTests()
    {
        _codexHome = Path.Combine(_root, "codex");
        Directory.CreateDirectory(_codexHome);
        _store = new AccountStore(_codexHome, Path.Combine(_root, "data"));
    }

    public void Dispose() => Directory.Delete(_root, recursive: true);

    private UsageMonitor NewMonitor(UsageCache? cache = null) => new(
        UsageHttp.CodexSource(_store, bearer =>
        {
            _calls.Add(bearer);
            return Task.FromResult(_response);
        }),
        () => _now, cache, "codex");

    private Account Register(string email, string accountId, DateTimeOffset? accessExpiry = null)
    {
        File.WriteAllBytes(
            Path.Combine(_codexHome, "auth.json"),
            AccountStoreTests.MakeAuth(email, accountId, accessExpiry: accessExpiry));
        return _store.RegisterCurrent();
    }

    private static UsageResponse Ok(int primary, int secondary) => new(200, Encoding.UTF8.GetBytes($$"""
        {
          "plan_type": "plus",
          "rate_limit": {
            "allowed": true, "limit_reached": false,
            "primary_window": { "used_percent": {{primary}}, "limit_window_seconds": 18000, "reset_after_seconds": 3600, "reset_at": {{Start.AddHours(1).ToUnixTimeSeconds()}} },
            "secondary_window": { "used_percent": {{secondary}}, "limit_window_seconds": 604800, "reset_after_seconds": 259200, "reset_at": {{Start.AddDays(3).ToUnixTimeSeconds()}} }
          }
        }
        """), null);

    // ───────────── 응답 해석 · 화면 글 ─────────────

    [Fact]
    public void Parse_reads_both_windows()
    {
        var windows = UsageFormat.Parse(Ok(42, 17).Body!, Start);

        Assert.Equal(42, windows!.Value.Primary!.UsedPercent);
        Assert.Equal(18000, windows.Value.Primary.WindowSeconds);
        Assert.Equal(Start.AddHours(1), windows.Value.Primary.ResetAt);
        Assert.Equal(17, windows.Value.Secondary!.UsedPercent);
    }

    [Fact]
    public void Parse_uses_remaining_seconds_when_reset_time_is_missing()
    {
        var json = "{\"rate_limit\":{\"primary_window\":{\"used_percent\":5,\"limit_window_seconds\":3600,\"reset_after_seconds\":120}}}";

        var windows = UsageFormat.Parse(Encoding.UTF8.GetBytes(json), Start);

        Assert.Equal(Start.AddSeconds(120), windows!.Value.Primary!.ResetAt);
        Assert.Null(windows.Value.Secondary);
    }

    [Fact]
    public void Parse_accepts_response_without_limits()
    {
        var windows = UsageFormat.Parse(Encoding.UTF8.GetBytes("{\"plan_type\":\"enterprise\",\"rate_limit\":null}"), Start);

        Assert.NotNull(windows);
        Assert.Null(windows.Value.Primary);
        Assert.Equal("사용량: 정보 없음", UsageFormat.Describe(new UsageSnapshot(UsageState.Ok, null, null, Start), Start));
    }

    [Theory]
    [InlineData("")]
    [InlineData("<html>blocked</html>")]
    [InlineData("[]")]
    public void Parse_returns_null_for_other_content(string text) =>
        Assert.Null(UsageFormat.Parse(Encoding.UTF8.GetBytes(text), Start));

    [Theory]
    [InlineData(18000, "5시간")]
    [InlineData(604800, "주간")]
    [InlineData(3600, "1시간")]
    [InlineData(86400, "24시간")]
    [InlineData(2592000, "30일")]
    [InlineData(0, "한도")]
    public void Label_names_window_by_length(long seconds, string expected) =>
        Assert.Equal(expected, UsageFormat.Label(seconds));

    [Fact]
    public void Describe_shows_percent_and_reset_time()
    {
        var windows = UsageFormat.Parse(Ok(42, 17).Body!, Start)!.Value;
        var snapshot = new UsageSnapshot(UsageState.Ok, windows.Primary, windows.Secondary, Start);

        var text = UsageFormat.Describe(snapshot, Start);

        var resetToday = Start.AddHours(1).ToLocalTime().ToString("HH:mm", CultureInfo.InvariantCulture);
        var resetLater = Start.AddDays(3).ToLocalTime().ToString("M/d HH:mm", CultureInfo.InvariantCulture);
        Assert.Equal($"5시간 42% ({resetToday} 초기화)  ·  주간 17% ({resetLater} 초기화)", text);
        Assert.Contains("/", resetLater);
    }

    [Fact]
    public void Describe_shows_zero_after_window_reset()
    {
        var windows = UsageFormat.Parse(Ok(42, 17).Body!, Start)!.Value;
        var snapshot = new UsageSnapshot(UsageState.Ok, windows.Primary, null, Start);

        Assert.Equal("5시간 0%", UsageFormat.Describe(snapshot, Start.AddHours(2)));
    }

    [Fact]
    public void ReadBearer_returns_token_account_and_expiry()
    {
        var expiry = Start.AddDays(10);

        var bearer = AuthFile.ReadBearer(AccountStoreTests.MakeAuth("a@example.com", "acc-a", accessExpiry: expiry));

        Assert.NotNull(bearer);
        Assert.EndsWith("access-a@example.com", bearer.Token);
        Assert.Equal("acc-a", bearer.AccountId);
        Assert.Equal(expiry, bearer.ExpiresAt);
    }

    [Fact]
    public void ReadBearer_returns_null_for_api_key_login() =>
        Assert.Null(AuthFile.ReadBearer(Encoding.UTF8.GetBytes("{\"auth_mode\":\"apikey\",\"OPENAI_API_KEY\":\"sk-test\"}")));

    // ───────────── 주기 조회 ─────────────

    [Fact]
    public async Task Refresh_asks_with_stored_login_of_each_account()
    {
        var a = Register("a@example.com", "acc-a");
        var b = Register("b@example.com", "acc-b");
        var monitor = NewMonitor();

        var changed = await monitor.RefreshAsync(b.Id, force: false);

        Assert.True(changed);
        Assert.Equal(["acc-a", "acc-b"], _calls.Select(c => c.AccountId));
        Assert.Equal(["access-a@example.com", "access-b@example.com"], _calls.Select(c => c.Token));
        Assert.Equal(42, monitor.Get(a.Id)!.Primary!.UsedPercent);
        Assert.Equal(UsageState.Ok, monitor.Get(b.Id)!.State);
    }

    [Fact]
    public async Task Refresh_asks_active_account_more_often_than_others()
    {
        var a = Register("a@example.com", "acc-a");
        Register("b@example.com", "acc-b");
        var monitor = NewMonitor();
        await monitor.RefreshAsync(a.Id, force: false);
        _calls.Clear();

        _now = Start + UsageMonitor.ActiveInterval - TimeSpan.FromSeconds(1);
        await monitor.RefreshAsync(a.Id, force: false);
        Assert.Empty(_calls);

        _now = Start + UsageMonitor.ActiveInterval;
        await monitor.RefreshAsync(a.Id, force: false);
        Assert.Equal(["acc-a"], _calls.Select(c => c.AccountId));

        _now = Start + UsageMonitor.IdleInterval;
        await monitor.RefreshAsync(a.Id, force: false);
        Assert.Contains("acc-b", _calls.Select(c => c.AccountId));
    }

    [Fact]
    public async Task Refresh_with_force_asks_all_accounts_now()
    {
        var a = Register("a@example.com", "acc-a");
        Register("b@example.com", "acc-b");
        var monitor = NewMonitor();
        await monitor.RefreshAsync(a.Id, force: false);
        _calls.Clear();

        await monitor.RefreshAsync(a.Id, force: true);

        Assert.Equal(2, _calls.Count);
    }

    [Fact]
    public async Task Refresh_does_not_send_expired_token()
    {
        var a = Register("a@example.com", "acc-a", accessExpiry: Start.AddMinutes(-1));
        var monitor = NewMonitor();

        await monitor.RefreshAsync(null, force: false);
        _now = Start + UsageMonitor.IdleInterval;
        await monitor.RefreshAsync(null, force: true);

        Assert.Empty(_calls);
        Assert.Equal(UsageState.Expired, monitor.Get(a.Id)!.State);
        Assert.Equal("사용량: 로그인 갱신 필요 (전환하면 갱신됩니다)", UsageFormat.Describe(monitor.Get(a.Id), _now));
    }

    [Fact]
    public async Task Refresh_asks_again_once_login_file_is_renewed()
    {
        var a = Register("a@example.com", "acc-a", accessExpiry: Start.AddMinutes(-1));
        var monitor = NewMonitor();
        await monitor.RefreshAsync(a.Id, force: false);

        // Codex 가 그 계정의 토큰을 갱신했다
        Register("a@example.com", "acc-a", accessExpiry: Start.AddDays(10));
        await monitor.RefreshAsync(a.Id, force: false);

        Assert.Single(_calls);
        Assert.Equal(UsageState.Ok, monitor.Get(a.Id)!.State);
    }

    [Fact]
    public async Task Refresh_stops_asking_after_unauthorized()
    {
        var a = Register("a@example.com", "acc-a");
        var monitor = NewMonitor();
        _response = new UsageResponse(401, null, null);

        await monitor.RefreshAsync(a.Id, force: false);
        _now = Start + UsageMonitor.IdleInterval;
        await monitor.RefreshAsync(a.Id, force: true);

        Assert.Single(_calls);
        Assert.Equal(UsageState.Expired, monitor.Get(a.Id)!.State);
    }

    [Fact]
    public async Task Refresh_backs_off_when_server_says_too_many_requests()
    {
        var a = Register("a@example.com", "acc-a");
        var monitor = NewMonitor();
        await monitor.RefreshAsync(a.Id, force: false);
        _calls.Clear();

        _response = new UsageResponse(429, null, null);
        _now = Start + UsageMonitor.ActiveInterval;
        await monitor.RefreshAsync(a.Id, force: false);
        Assert.Single(_calls);

        // 쉬는 동안은 직접 새로 고쳐도 묻지 않고, 받아 둔 값은 그대로 보인다
        _now += UsageMonitor.FirstBackoff - TimeSpan.FromSeconds(1);
        await monitor.RefreshAsync(a.Id, force: true);
        Assert.Single(_calls);
        Assert.Equal(42, monitor.Get(a.Id)!.Primary!.UsedPercent);

        _response = Ok(50, 20);
        _now += TimeSpan.FromSeconds(1);
        await monitor.RefreshAsync(a.Id, force: false);
        Assert.Equal(50, monitor.Get(a.Id)!.Primary!.UsedPercent);
    }

    [Theory]
    [InlineData(0, 5)]
    [InlineData(60, 60)]
    public async Task Server_wait_time_is_followed_only_when_it_is_longer(int serverMinutes, int waitedMinutes)
    {
        var a = Register("a@example.com", "acc-a");
        var monitor = NewMonitor();
        await monitor.RefreshAsync(a.Id, force: false);
        _calls.Clear();

        // 0초를 알려 주는 서버를 그대로 믿으면 3초마다 다시 묻게 된다
        _response = new UsageResponse(429, null, TimeSpan.FromMinutes(serverMinutes));
        _now = Start + UsageMonitor.ActiveInterval;
        await monitor.RefreshAsync(a.Id, force: false);
        _now += TimeSpan.FromMinutes(waitedMinutes) - TimeSpan.FromSeconds(1);
        await monitor.RefreshAsync(a.Id, force: false);
        Assert.Single(_calls);

        _now += TimeSpan.FromSeconds(1);
        await monitor.RefreshAsync(a.Id, force: false);
        Assert.Equal(2, _calls.Count);
    }

    [Fact]
    public async Task Card_says_when_it_asks_again_while_there_is_nothing_to_show()
    {
        var a = Register("a@example.com", "acc-a");
        var monitor = NewMonitor();
        _response = new UsageResponse(429, null, null);

        // 값이 없는 채로 거절당하면 화면을 다시 그리게 하고, 다시 묻는 시각을 알린다
        Assert.True(await monitor.RefreshAsync(a.Id, force: false));
        Assert.Null(monitor.Get(a.Id));
        Assert.Equal(Start + UsageMonitor.FirstBackoff, monitor.RetryAt(a.Id));
        var retry = (Start + UsageMonitor.FirstBackoff).ToLocalTime().ToString("HH:mm", CultureInfo.InvariantCulture);
        var (bars, note) = UsageFormat.Bars(monitor.Get(a.Id), _now, monitor.RetryAt(a.Id));
        Assert.Empty(bars);
        Assert.Equal($"요청이 많아 {retry} 에 다시 조회합니다", note);

        // 값을 받으면 안내는 사라진다
        _response = Ok(50, 20);
        _now += UsageMonitor.FirstBackoff;
        await monitor.RefreshAsync(a.Id, force: false);
        Assert.Null(monitor.RetryAt(a.Id));
        Assert.Null(UsageFormat.Bars(monitor.Get(a.Id), _now, monitor.RetryAt(a.Id)).Note);
    }

    [Fact]
    public async Task Bars_stay_while_waiting_when_there_is_an_earlier_value()
    {
        var a = Register("a@example.com", "acc-a");
        var monitor = NewMonitor();
        await monitor.RefreshAsync(a.Id, force: false);

        _response = new UsageResponse(429, null, null);
        _now = Start + UsageMonitor.ActiveInterval;
        Assert.False(await monitor.RefreshAsync(a.Id, force: false));

        var (bars, note) = UsageFormat.Bars(monitor.Get(a.Id), _now, monitor.RetryAt(a.Id));
        Assert.Equal(2, bars.Count);
        Assert.Null(note);
    }

    [Fact]
    public async Task Last_values_are_shown_again_after_a_restart()
    {
        var path = Path.Combine(_root, "data", "usage.json");
        var a = Register("a@example.com", "acc-a");
        await NewMonitor(new UsageCache(path)).RefreshAsync(a.Id, force: false);

        // 다시 띄운 뒤에는 묻기 전에도, 거절당한 뒤에도 보관한 값이 보인다
        _response = new UsageResponse(429, null, null);
        _now = Start.AddMinutes(30);
        var monitor = NewMonitor(new UsageCache(path));
        Assert.Equal(42, monitor.Get(a.Id)!.Primary!.UsedPercent);
        await monitor.RefreshAsync(a.Id, force: false);
        Assert.Equal(42, monitor.Get(a.Id)!.Primary!.UsedPercent);
        Assert.Equal(17, monitor.Get(a.Id)!.Secondary!.UsedPercent);
        Assert.Equal(Start, monitor.Get(a.Id)!.At);

        // 토큰은 파일에 담지 않는다
        var saved = File.ReadAllText(path);
        Assert.DoesNotContain("token", saved, StringComparison.OrdinalIgnoreCase);
        Assert.DoesNotContain("example.com", saved);
    }

    [Fact]
    public async Task Saved_values_follow_the_accounts_and_a_broken_file_is_ignored()
    {
        var path = Path.Combine(_root, "data", "usage.json");
        var a = Register("a@example.com", "acc-a");
        var monitor = NewMonitor(new UsageCache(path));
        await monitor.RefreshAsync(a.Id, force: false);
        Assert.NotNull(new UsageCache(path).Get($"codex:{a.Id}"));

        // 지운 계정의 값은 파일에서도 지운다
        _store.Remove(a.Id);
        await monitor.RefreshAsync(null, force: false);
        Assert.Null(new UsageCache(path).Get($"codex:{a.Id}"));

        File.WriteAllText(path, "{ broken");
        Assert.Null(new UsageCache(path).Get($"codex:{a.Id}"));
    }

    [Fact]
    public async Task Refresh_keeps_last_values_when_server_is_unreachable()
    {
        var a = Register("a@example.com", "acc-a");
        var monitor = NewMonitor();
        await monitor.RefreshAsync(a.Id, force: false);

        _response = new UsageResponse(0, null, null);
        _now = Start + UsageMonitor.ActiveInterval;
        await monitor.RefreshAsync(a.Id, force: false);

        Assert.Equal(UsageState.Ok, monitor.Get(a.Id)!.State);
        Assert.Equal(42, monitor.Get(a.Id)!.Primary!.UsedPercent);
    }

    [Fact]
    public async Task Refresh_reports_failure_when_nothing_was_ever_received()
    {
        var a = Register("a@example.com", "acc-a");
        var monitor = NewMonitor();
        _response = new UsageResponse(403, Encoding.UTF8.GetBytes("<html>blocked</html>"), null);

        await monitor.RefreshAsync(a.Id, force: false);

        Assert.Equal("사용량: 조회 실패", UsageFormat.Describe(monitor.Get(a.Id), _now));
    }

    [Fact]
    public async Task Refresh_forgets_removed_account()
    {
        var a = Register("a@example.com", "acc-a");
        var monitor = NewMonitor();
        await monitor.RefreshAsync(a.Id, force: false);

        _store.Remove(a.Id);
        await monitor.RefreshAsync(null, force: false);

        Assert.Null(monitor.Get(a.Id));
    }
}

/// <summary>패널에 보일 내용과 그리기. 가짜 폴더만 쓰고 창은 띄우지 않는다.</summary>
public sealed class PanelTests : IDisposable
{
    private static readonly DateTimeOffset Start = new(2026, 12, 18, 10, 0, 0, TimeSpan.FromHours(9));

    private readonly string _root = Path.Combine(Path.GetTempPath(), "ai-account-switcher-tests", Guid.NewGuid().ToString("N"));
    private readonly string _codexHome;
    private readonly AccountStore _codex;
    private readonly ClaudeFiles _desktopFiles;
    private readonly ClaudeStore _claude;
    private readonly ClaudeCodeFiles _files;
    private readonly ClaudeCodeStore _code;
    private readonly UsageMonitor _codexUsage;

    public PanelTests()
    {
        _codexHome = Path.Combine(_root, "codex");
        Directory.CreateDirectory(_codexHome);
        _codex = new AccountStore(_codexHome, Path.Combine(_root, "data"));
        _desktopFiles = new ClaudeFiles(Path.Combine(_root, "claude-app"));
        _claude = new ClaudeStore(Path.Combine(_root, "data", "claude"), () => Directory.Exists(_desktopFiles.Dir) ? _desktopFiles : null);
        _files = new ClaudeCodeFiles(Path.Combine(_root, ".claude"), Path.Combine(_root, ".claude.json"));
        _code = new ClaudeCodeStore(Path.Combine(_root, "data", "claude-code"), () => _files);
        _codexUsage = new UsageMonitor(UsageHttp.CodexSource(_codex, _ => Task.FromResult(new UsageResponse(200, Encoding.UTF8.GetBytes(
            "{\"rate_limit\":{\"secondary_window\":{\"used_percent\":92,\"limit_window_seconds\":604800,\"reset_at\":"
            + DateTimeOffset.Now.AddDays(3).ToUnixTimeSeconds() + "}}}"), null))));
    }

    public void Dispose() => Directory.Delete(_root, recursive: true);

    private static Task<UsageResponse> NoAnswer(BearerToken bearer) => Task.FromResult(new UsageResponse(0, null, null));

    private void SignInCodex(string email, string accountId, string plan = "plus") =>
        File.WriteAllBytes(Path.Combine(_codexHome, "auth.json"), AccountStoreTests.MakeAuth(email, accountId, plan: plan));

    private void SignInCode(string token)
    {
        Directory.CreateDirectory(_files.Dir);
        File.WriteAllText(_files.CredentialsPath,
            "{\"claudeAiOauth\":{\"accessToken\":\"a-" + token + "\",\"refreshToken\":\"r-" + token + "\",\"expiresAt\":"
            + DateTimeOffset.Now.AddHours(5).ToUnixTimeMilliseconds() + ",\"subscriptionType\":\"max\"}}");
    }

    // 알림 영역 아이콘과 창은 STA 스레드에서 만들어야 한다
    private void WithApp(Action<TrayApp> body)
    {
        Exception? error = null;
        var thread = new Thread(() =>
        {
            try
            {
                var claudeUsage = new UsageMonitor(new UsageSource(() => _claude.Accounts, _claude.Stamp, _claude.Bearer, NoAnswer, UsageFormat.ParseClaude));
                var codeUsage = new UsageMonitor(new UsageSource(() => _code.Accounts, _code.Stamp, _code.Bearer, NoAnswer, UsageFormat.ParseClaude));
                using var app = new TrayApp(_codex, _codexUsage, _claude, claudeUsage, _code, codeUsage, NoAnswer);
                body(app);
            }
            catch (Exception ex)
            {
                error = ex;
            }
        });
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        thread.Join();
        if (error != null)
            System.Runtime.ExceptionServices.ExceptionDispatchInfo.Capture(error).Throw();
    }

    // ───────────── 사용량 막대 ─────────────

    [Fact]
    public void Bars_list_every_window_with_its_reset_time()
    {
        var snapshot = new UsageSnapshot(
            UsageState.Ok,
            new UsageWindow(42, 5 * 3600, Start.AddHours(1)),
            new UsageWindow(17.4, 7 * 24 * 3600, Start.AddDays(3)),
            Start,
            [new UsageWindow(74, 7 * 24 * 3600, Start.AddDays(3), "Fable")]);

        var (bars, note) = UsageFormat.Bars(snapshot, Start);

        var today = Start.AddHours(1).ToLocalTime().ToString("HH:mm", CultureInfo.InvariantCulture);
        var later = Start.AddDays(3).ToLocalTime().ToString("M/d HH:mm", CultureInfo.InvariantCulture);
        Assert.Null(note);
        Assert.Equal(
            [new UsageBar("5시간", 42, today), new UsageBar("주간", 17, later), new UsageBar("Fable 주간", 74, later)],
            bars);
    }

    [Fact]
    public void Bars_start_again_from_zero_after_the_window_reset()
    {
        var snapshot = new UsageSnapshot(UsageState.Ok, new UsageWindow(42, 5 * 3600, Start.AddHours(1)), null, Start);

        var (bars, _) = UsageFormat.Bars(snapshot, Start.AddHours(2));

        Assert.Equal([new UsageBar("5시간", 0, null)], bars);
    }

    [Fact]
    public void Bars_say_why_there_is_nothing_to_draw()
    {
        Assert.Equal(([], null), UsageFormat.Bars(null, Start));
        Assert.Equal("로그인 갱신 필요 (전환하면 갱신됩니다)", UsageFormat.Bars(new UsageSnapshot(UsageState.Expired, null, null, Start), Start).Note);
        Assert.Equal("사용량 조회 실패", UsageFormat.Bars(new UsageSnapshot(UsageState.Failed, null, null, Start), Start).Note);
        Assert.Equal("사용량 정보 없음", UsageFormat.Bars(new UsageSnapshot(UsageState.Ok, null, null, Start), Start).Note);
    }

    // ───────────── 화면 내용 ─────────────

    [Fact]
    public void Main_page_leaves_out_a_service_without_account_or_login() => WithApp(app =>
    {
        var page = app.MainPage();

        Assert.Contains("등록한 계정이 없습니다", Assert.IsType<PanelNote>(Assert.Single(page.Items)).Text);
        Assert.Collection(
            page.Footer!,
            item => Assert.IsType<PanelDivider>(item),
            item => Assert.Equal("계정 추가", Assert.IsType<PanelRow>(item).Text));
    });

    [Fact]
    public async Task Main_page_shows_a_card_per_account_and_only_other_accounts_can_be_clicked()
    {
        SignInCodex("dev@example.com", "acc-a", plan: "team");
        var work = _codex.RegisterCurrent("회사 계정");
        SignInCodex("me@example.com", "acc-b");
        _codex.RegisterCurrent();
        await _codexUsage.RefreshAsync(work.Id, force: true);

        WithApp(app =>
        {
            var page = app.MainPage();

            Assert.Equal("Codex", Assert.IsType<PanelHeading>(page.Items[0]).Text);
            var first = Assert.IsType<PanelCard>(page.Items[1]);
            var second = Assert.IsType<PanelCard>(page.Items[2]);
            Assert.Equal(3, page.Items.Count);

            // 이름에 이미 들어 있는 이메일은 되풀이해 적지 않는다
            Assert.Equal(("me@example.com", null, true), (first.Name, first.Detail, first.Active));
            Assert.Equal(("회사 계정", "dev@example.com", "team", false), (second.Name, second.Detail, second.Plan, second.Active));
            Assert.Null(first.Click);
            Assert.NotNull(second.Click);
            Assert.NotNull(first.More);
            Assert.NotNull(second.More);
            Assert.Equal(("주간", 92), (second.Bars[0].Label, second.Bars[0].Percent));
            Assert.NotEqual(first.Tint, second.Tint);
            Assert.NotNull(page.Updated);
        });
    }

    [Fact]
    public void Each_group_shows_its_active_account_first_and_keeps_other_accounts_in_registration_order()
    {
        foreach (var name in new[] { "A", "B", "C" })
        {
            SignInCodex($"{name}@example.com", $"acc-{name}");
            _codex.RegisterCurrent(name);
            _claude.Register($"uuid-{name}", null, name);
        }
        Directory.CreateDirectory(_desktopFiles.Dir);
        File.WriteAllText(_desktopFiles.ConfigPath, """{"lastKnownAccountUuid":"uuid-B","oauth:tokenCacheV2":"test"}""");

        WithApp(app =>
        {
            var items = app.MainPage().Items;
            Assert.Equal("Codex", Assert.IsType<PanelHeading>(items[0]).Text);
            Assert.Equal("Claude", Assert.IsType<PanelHeading>(items[4]).Text);
            var cards = items.OfType<PanelCard>().ToArray();
            Assert.Equal([("C", true), ("A", false), ("B", false), ("B", true), ("A", false), ("C", false)],
                cards.Select(card => (card.Name, card.Active)));

            SignInCodex("A@example.com", "acc-A");
            var after = app.MainPage().Items.OfType<PanelCard>().ToArray();
            Assert.Equal(["A", "B", "C", "B", "A", "C"], after.Select(card => card.Name));
            Assert.Equal(cards[0].Tint, after[2].Tint);
        });
    }

    [Fact]
    public void Login_that_is_not_registered_gets_a_register_card()
    {
        SignInCodex("new@example.com", "acc-new");
        SignInCode("one");

        WithApp(app =>
        {
            // Claude Code 는 누구 로그인인지 확인하기 전에는 등록할 수 없다
            var before = app.MainPage().Items;
            Assert.Equal("Codex", Assert.IsType<PanelHeading>(before[0]).Text);
            var codex = Assert.IsType<PanelLogin>(before[1]);
            Assert.Contains("new@example.com", codex.Label);
            Assert.NotNull(codex.Register);
            Assert.Equal("Claude Code (터미널)", Assert.IsType<PanelHeading>(before[2]).Text);
            Assert.Contains("확인하는 중", Assert.IsType<PanelNote>(before[3]).Text);

            _code.Identify(_code.Current().Login!.Stamp, new ClaudeProfile("u-new", "code@example.com", null, "Max"));

            Assert.Equal("code@example.com", Assert.IsType<PanelLogin>(app.MainPage().Items[3]).Label);
        });
    }

    [Fact]
    public void Add_page_offers_only_the_services_found_on_this_pc()
    {
        WithApp(app => Assert.Equal(["Codex"], app.AddPage().Items.OfType<PanelRow>().Select(r => r.Text)));

        SignInCode("one");

        WithApp(app => Assert.Equal(["Codex", "Claude Code"], app.AddPage().Items.OfType<PanelRow>().Select(r => r.Text)));
    }

    // ───────────── 그리기 · 설정 ─────────────

    [Theory]
    [InlineData(1f, 360)]
    [InlineData(1.75f, 630)]
    public void Every_page_draws_at_the_screen_scale(float scale, int width)
    {
        SignInCodex("dev@example.com", "acc-a", plan: "team");
        var work = _codex.RegisterCurrent("회사 계정");
        SignInCodex("new@example.com", "acc-new");
        SignInCode("one");

        WithApp(app =>
        {
            Func<PanelPage>[] pages = [app.MainPage, app.AddPage, app.SettingsPage, () => app.AccountPage(work, "Codex", _codex.Rename, _codex.Remove)];
            foreach (var page in pages)
            {
                foreach (var theme in new[] { Theme.Light, Theme.Dark })
                {
                    using var drawn = app.Panel.Preview(page, scale, theme, hot: 1);

                    Assert.Equal(width, drawn.Width);
                    Assert.InRange(drawn.Height, (int)(80 * scale), (int)(600 * scale));
                    Assert.Equal(theme.Back.ToArgb(), drawn.GetPixel(2, drawn.Height - 2).ToArgb());
                }
            }

            // 카드가 있는 화면이 더 길다
            using var main = app.Panel.Preview(app.MainPage, scale, Theme.Light);
            using var add = app.Panel.Preview(app.AddPage, scale, Theme.Light);
            Assert.True(main.Height > add.Height);
        });
    }

    [Fact]
    public void Add_row_stays_at_the_bottom_when_the_cards_do_not_fit()
    {
        for (var i = 0; i < 8; i++)
        {
            SignInCodex($"user{i}@example.com", $"acc-{i}");
            _codex.RegisterCurrent();
        }

        WithApp(app =>
        {
            const int limit = 300;
            using var whole = app.Panel.Preview(app.MainPage, 1f, Theme.Light);
            using var top = app.Panel.Preview(app.MainPage, 1f, Theme.Light, height: limit);
            using var scrolled = app.Panel.Preview(app.MainPage, 1f, Theme.Light, height: limit, scroll: 200);

            // 다 들어가지 않으면 정한 높이까지만 쓴다
            Assert.True(whole.Height > limit);
            Assert.Equal(limit, top.Height);

            // 맨 아래 계정 추가 줄은 전체를 그린 것과 같고, 스크롤해도 그대로다
            const int footer = 40;
            Assert.True(SameRows(whole, whole.Height - footer, top, limit - footer, footer));
            Assert.True(SameRows(top, limit - footer, scrolled, limit - footer, footer));

            // 그 위의 카드 자리는 스크롤하면 달라진다
            Assert.False(SameRows(top, 60, scrolled, 60, 150));
        });
    }

    private static bool SameRows(Bitmap a, int fromA, Bitmap b, int fromB, int rows)
    {
        for (var y = 0; y < rows; y++)
        {
            // 오른쪽 끝의 스크롤 위치 막대는 빼고 견준다
            for (var x = 0; x < a.Width - 8; x++)
            {
                if (a.GetPixel(x, fromA + y) != b.GetPixel(x, fromB + y))
                    return false;
            }
        }

        return true;
    }

    [Fact]
    public void Settings_keep_the_screen_mode_and_fall_back_when_the_file_is_broken()
    {
        var path = Path.Combine(_root, "data", "settings.json");
        Assert.Equal(ThemeMode.Auto, new PanelSettings(path).Mode);

        new PanelSettings(path).Mode = ThemeMode.Dark;

        Assert.Equal(ThemeMode.Dark, new PanelSettings(path).Mode);
        File.WriteAllText(path, "{\"theme\":\"보라\"");
        Assert.Equal(ThemeMode.Auto, new PanelSettings(path).Mode);
    }

    [Fact]
    public void Creating_the_tray_panel_does_not_register_the_test_host_at_startup()
    {
        WithApp(app => app.SettingsPage());

        Assert.False(new PanelSettings(Path.Combine(_codex.DataDir, "settings.json")).AutoStartSet);
    }

    [Theory]
    [InlineData(false, null, true)]
    [InlineData(true, null, false)]
    [InlineData(true, "\"C:\\Apps\\AI Account Switcher.exe\"", false)]
    [InlineData(true, "C:\\Apps\\testhost.exe", true)]
    [InlineData(true, "\"D:\\Old\\AI Account Switcher.exe\"", true)]
    public void Start_with_windows_defaults_to_on_and_only_repairs_existing_entries(
        bool initialized, string? command, bool shouldRegister)
    {
        Assert.Equal(shouldRegister, TrayApp.ShouldRegisterAutoStart(initialized, command, @"C:\Apps\AI Account Switcher.exe"));
    }

    [Fact]
    public void Settings_remember_that_start_with_windows_was_turned_on_once()
    {
        var path = Path.Combine(_root, "data", "settings.json");
        Assert.False(new PanelSettings(path).AutoStartSet);

        new PanelSettings(path).AutoStartSet = true;
        var settings = new PanelSettings(path);
        Assert.True(settings.AutoStartSet);

        settings.Mode = ThemeMode.Dark;
        Assert.True(new PanelSettings(path).AutoStartSet);
        Assert.Equal(ThemeMode.Dark, new PanelSettings(path).Mode);
    }
}
