using System.Security.Cryptography;
using System.Text;
using Xunit;

namespace AIAccountSwitcher.Tests;

/// <summary>임시 폴더에 만든 가짜 Claude 데이터 폴더만 쓴다. 실제 Claude 의 파일과 서버는 건드리지 않는다.</summary>
public sealed class ClaudeTests : IDisposable
{
    private const string UuidA = "aaaaaaaa-0000-4000-8000-000000000001";
    private const string UuidB = "bbbbbbbb-0000-4000-8000-000000000002";

    private static readonly DateTimeOffset Later = new(2027, 1, 20, 0, 0, 0, TimeSpan.Zero);

    private readonly string _root = Path.Combine(Path.GetTempPath(), "ai-account-switcher-tests", Guid.NewGuid().ToString("N"));
    private readonly ClaudeFiles _files;
    private readonly byte[] _key = RandomNumberGenerator.GetBytes(32);
    private readonly ClaudeStore _store;
    private bool _closed = true;

    public ClaudeTests()
    {
        _files = new ClaudeFiles(Path.Combine(_root, "claude-app"));
        Directory.CreateDirectory(Path.Combine(_files.Dir, "Network"));

        // Claude 와 같은 방식으로, Windows 사용자 계정으로 잠근 열쇠를 Local State 에 둔다
        var locked = ProtectedData.Protect(_key, null, DataProtectionScope.CurrentUser);
        var blob = Encoding.ASCII.GetBytes(ClaudeCrypto.KeyHeader).Concat(locked).ToArray();
        File.WriteAllText(_files.LocalStatePath, "{\"os_crypt\":{\"audit_enabled\":true,\"encrypted_key\":\"" + Convert.ToBase64String(blob) + "\"}}");

        _store = new ClaudeStore(Path.Combine(_root, "data"), () => _files);
    }

    public void Dispose() => Directory.Delete(_root, recursive: true);

    // ───────────── 가짜 자료 ─────────────

    private string TokenCache(string uuid, string token, DateTimeOffset? expiresAt = null)
    {
        var plain = Encoding.UTF8.GetBytes($$"""
            {
              "acct:{{uuid}}|client:org:aud:user:inference": { "token": "wrong-scope", "expiresAt": {{Later.AddDays(9).ToUnixTimeMilliseconds()}} },
              "acct:{{uuid}}|client:org:aud:user:inference user:profile": { "token": "{{token}}", "expiresAt": {{(expiresAt ?? Later).ToUnixTimeMilliseconds()}} },
              "acct:someone-else|client:org:aud:user:profile": { "token": "other-account", "expiresAt": {{Later.AddDays(9).ToUnixTimeMilliseconds()}} }
            }
            """);
        var nonce = RandomNumberGenerator.GetBytes(ClaudeCrypto.NonceSize);
        var cipher = new byte[plain.Length];
        var tag = new byte[ClaudeCrypto.TagSize];
        using var aes = new AesGcm(_key, ClaudeCrypto.TagSize);
        aes.Encrypt(nonce, plain, cipher, tag);
        return Convert.ToBase64String([.. Encoding.ASCII.GetBytes(ClaudeCrypto.ValueHeader), .. nonce, .. cipher, .. tag]);
    }

    // Claude 가 쓰는 모양(탭 들여쓰기, 끝 줄바꿈 없음)의 config.json
    private static string Config(string? uuid, string? tokenCache, string locale = "ko-KR")
    {
        var lines = new List<string>
        {
            $"\t\"locale\": \"{locale}\"",
            "\t\"bootFrameLayout\": {\n\t\t\"width\": 1280,\n\t\t\"sidebar\": [\n\t\t\t1,\n\t\t\t2.50\n\t\t]\n\t}",
        };
        if (uuid != null)
            lines.Add($"\t\"lastKnownAccountUuid\": \"{uuid}\"");
        if (tokenCache != null)
        {
            lines.Add($"\t\"oauth:tokenCache\": \"old-{uuid}\"");
            lines.Add($"\t\"oauth:tokenCacheV2\": \"{tokenCache}\"");
        }

        lines.Add("\t\"updaterAppliedTimes\": 3");
        return "{\n" + string.Join(",\n", lines) + "\n}";
    }

    private void SignIn(string uuid, string token, string cookies)
    {
        File.WriteAllText(_files.ConfigPath, Config(uuid, TokenCache(uuid, token)));
        File.WriteAllText(_files.CookiePaths[0], cookies);
        File.WriteAllText(_files.CookiePaths[1], "");
    }

    private bool Closed() => _closed;

    private string LiveConfig() => File.ReadAllText(_files.ConfigPath);

    private string LiveCookies() => File.ReadAllText(_files.CookiePaths[0]);

    // A 로 로그인해 등록하고, 로그인 화면으로 보낸 뒤 B 로 로그인해 등록한다
    private (Account A, Account B) RegisterTwo()
    {
        SignIn(UuidA, "token-a", "cookies-a");
        var a = _store.Register(UuidA, new ClaudeProfile(UuidA, "a@example.com", "A", "Max"));
        _store.ClearLogin(Closed);
        SignIn(UuidB, "token-b", "cookies-b");
        var b = _store.Register(UuidB, new ClaudeProfile(UuidB, "b@example.com", "B", "Pro"));
        return (a, b);
    }

    // ───────────── config.json 다루기 ─────────────

    [Fact]
    public void JsonEntries_writes_back_the_same_bytes()
    {
        var text = Config(UuidA, "cache-value");

        var written = JsonEntries.Parse(Encoding.UTF8.GetBytes(text)).ToBytes();

        Assert.Equal(text, Encoding.UTF8.GetString(written));
    }

    [Fact]
    public void JsonEntries_changes_only_the_touched_entries()
    {
        var entries = JsonEntries.Parse(Encoding.UTF8.GetBytes(Config(UuidA, "cache-value")));

        entries.Set("lastKnownAccountUuid", $"\"{UuidB}\"");
        entries.Remove("oauth:tokenCache");

        var expected = Config(UuidA, "cache-value")
            .Replace($"\t\"oauth:tokenCache\": \"old-{UuidA}\",\n", "")
            .Replace(UuidA, UuidB);
        Assert.Equal(expected, Encoding.UTF8.GetString(entries.ToBytes()));
    }

    [Fact]
    public void JsonEntries_skips_a_leading_byte_order_mark()
    {
        byte[] bytes = [0xEF, 0xBB, 0xBF, .. "{\"a\": 1}"u8];

        Assert.Equal("1", JsonEntries.Parse(bytes).GetRaw("a"));
    }

    [Fact]
    public void Newest_picks_the_folder_whose_config_was_written_last()
    {
        var old = Directory.CreateDirectory(Path.Combine(_root, "old")).FullName;
        var empty = Directory.CreateDirectory(Path.Combine(_root, "empty")).FullName;
        File.WriteAllText(Path.Combine(old, "config.json"), "{}");
        File.SetLastWriteTimeUtc(Path.Combine(old, "config.json"), DateTime.UtcNow.AddDays(-3));
        File.WriteAllText(_files.ConfigPath, "{}");

        Assert.Equal(_files.Dir, ClaudeFiles.Newest([old, empty, _files.Dir])?.Dir);
        Assert.Null(ClaudeFiles.Newest([empty, Path.Combine(_root, "missing")]));
    }

    // ───────────── 토큰 풀기 ─────────────

    [Fact]
    public void Token_is_unlocked_with_the_key_from_Local_State()
    {
        var key = ClaudeCrypto.LoadKey(_files.LocalStatePath);
        var plain = ClaudeCrypto.Decrypt(key, TokenCache(UuidA, "token-a"));

        var bearer = ClaudeCrypto.PickToken(plain, UuidA);

        Assert.Equal("token-a", bearer?.Token);
        Assert.Equal(Later, bearer?.ExpiresAt);
    }

    [Fact]
    public void PickToken_ignores_other_accounts()
    {
        var plain = ClaudeCrypto.Decrypt(_key, TokenCache(UuidA, "token-a"));

        Assert.Null(ClaudeCrypto.PickToken(plain, UuidB));
    }

    [Fact]
    public void Decrypt_rejects_a_value_changed_after_locking()
    {
        var bytes = Convert.FromBase64String(TokenCache(UuidA, "token-a"));
        bytes[^1] ^= 0xFF;

        Assert.ThrowsAny<CryptographicException>(() => ClaudeCrypto.Decrypt(_key, Convert.ToBase64String(bytes)));
    }

    // ───────────── 지금 로그인 ─────────────

    [Fact]
    public void Current_is_empty_without_a_token_cache()
    {
        File.WriteAllText(_files.ConfigPath, Config(UuidA, null));

        Assert.Null(_store.Current().Uuid);
    }

    [Fact]
    public void Current_follows_the_config_file()
    {
        SignIn(UuidA, "token-a", "cookies-a");
        var a = _store.Register(UuidA, null, "회사");
        Assert.Equal((UuidA, a), _store.Current());

        SignIn(UuidB, "token-b-longer", "cookies-b");

        Assert.Equal((UuidB, null), _store.Current());
    }

    [Fact]
    public void Register_names_the_account_by_email_and_keeps_names_apart()
    {
        var first = _store.Register(UuidA, new ClaudeProfile(UuidA, "same@example.com", "A", "Max"));
        var second = _store.Register(UuidB, new ClaudeProfile(UuidB, "same@example.com", "B", "Pro"));
        var third = _store.Register("cccccccc-0000-4000-8000-000000000003", null);

        Assert.Equal("same@example.com", first.Name);
        Assert.Equal("same@example.com (Pro)", second.Name);
        Assert.Equal("Claude 계정 cccccccc", third.Name);
    }

    // ───────────── 전환 ─────────────

    [Fact]
    public void Switch_swaps_the_sign_in_and_leaves_other_settings_alone()
    {
        var (a, b) = RegisterTwo();
        var cacheB = JsonEntries.Parse(File.ReadAllBytes(_files.ConfigPath)).GetString("oauth:tokenCacheV2");

        _store.Switch(a.Id, Closed);

        var config = JsonEntries.Parse(File.ReadAllBytes(_files.ConfigPath));
        Assert.Equal(UuidA, config.GetString("lastKnownAccountUuid"));
        Assert.Equal($"old-{UuidA}", config.GetString("oauth:tokenCache"));
        Assert.Equal("token-a", _store.Bearer(a)?.Token);
        Assert.Equal("cookies-a", LiveCookies());
        Assert.Equal("\"ko-KR\"", config.GetRaw("locale"));
        Assert.Equal("3", config.GetRaw("updaterAppliedTimes"));
        Assert.Equal((UuidA, a), _store.Current());

        // 떠난 계정의 로그인은 보관돼 있어 되돌아갈 수 있다
        _store.Switch(b.Id, Closed);
        Assert.Equal(cacheB, JsonEntries.Parse(File.ReadAllBytes(_files.ConfigPath)).GetString("oauth:tokenCacheV2"));
        Assert.Equal("cookies-b", LiveCookies());
    }

    [Fact]
    public void Switch_keeps_the_latest_tokens_of_the_account_it_leaves()
    {
        var (a, b) = RegisterTwo();
        _store.Switch(a.Id, Closed);

        // Claude 가 A 로 도는 동안 토큰과 쿠키를 새로 받았다
        SignIn(UuidA, "token-a-renewed", "cookies-a-renewed");
        _store.Switch(b.Id, Closed);
        _store.Switch(a.Id, Closed);

        Assert.Equal("token-a-renewed", _store.Bearer(a)?.Token);
        Assert.Equal("cookies-a-renewed", LiveCookies());
    }

    [Fact]
    public void Switch_registers_an_unknown_account_before_leaving_it()
    {
        SignIn(UuidA, "token-a", "cookies-a");
        var a = _store.Register(UuidA, null, "A");
        _store.ClearLogin(Closed);
        SignIn(UuidB, "token-b", "cookies-b");
        _store.SeenProfile = new ClaudeProfile(UuidB, "b@example.com", "B", "Pro");

        _store.Switch(a.Id, Closed);

        var b = Assert.Single(_store.Accounts, x => x.Identity == UuidB);
        Assert.Equal("b@example.com", b.Name);
        _store.Switch(b.Id, Closed);
        Assert.Equal("cookies-b", LiveCookies());
    }

    [Fact]
    public void Switch_to_the_signed_in_account_changes_nothing()
    {
        var (_, b) = RegisterTwo();
        var before = LiveConfig();

        _store.Switch(b.Id, Closed);

        Assert.Equal(before, LiveConfig());
    }

    [Fact]
    public void PrepareSwitch_refuses_an_account_without_a_saved_sign_in()
    {
        SignIn(UuidA, "token-a", "cookies-a");
        _store.Register(UuidA, null, "A");
        var b = _store.Register(UuidB, null, "B");

        var error = Assert.Throws<InvalidOperationException>(() => _store.PrepareSwitch(b.Id));

        Assert.Contains("보관된 로그인 정보가 없습니다", error.Message);
    }

    [Fact]
    public void ClearLogin_saves_the_sign_in_and_removes_it_from_Claude()
    {
        SignIn(UuidA, "token-a", "cookies-a");
        var a = _store.Register(UuidA, null, "A");

        _store.ClearLogin(Closed);

        var config = JsonEntries.Parse(File.ReadAllBytes(_files.ConfigPath));
        Assert.DoesNotContain(config.Names, n => ClaudeFiles.AuthKeys.Contains(n));
        Assert.Equal("\"ko-KR\"", config.GetRaw("locale"));
        Assert.False(File.Exists(_files.CookiePaths[0]));
        Assert.True(_store.PendingAdd);
        Assert.Null(_store.Current().Uuid);
        Assert.Equal("token-a", _store.Bearer(a)?.Token);
    }

    // ───────────── 그만두기 · 되돌리기 ─────────────

    [Fact]
    public void Switch_is_called_off_when_Claude_keeps_a_sign_in_entry_we_do_not_know()
    {
        var (a, _) = RegisterTwo();
        var text = LiveConfig().Replace("\t\"updaterAppliedTimes\"", "\t\"oauth:tokenCacheV3\": \"new\",\n\t\"updaterAppliedTimes\"");
        File.WriteAllText(_files.ConfigPath, text);

        var error = Assert.Throws<ClaudeAbortException>(() => _store.Switch(a.Id, Closed));

        Assert.Contains("oauth:tokenCacheV3", error.Message);
        Assert.Equal(text, LiveConfig());
        Assert.Equal("cookies-b", LiveCookies());
    }

    [Fact]
    public void Switch_is_called_off_when_Claude_is_running_again()
    {
        var (a, _) = RegisterTwo();
        var before = LiveConfig();
        _closed = false;

        Assert.Throws<ClaudeAbortException>(() => _store.Switch(a.Id, Closed));

        Assert.Equal(before, LiveConfig());
        Assert.Equal("cookies-b", LiveCookies());
    }

    [Fact]
    public void Failed_switch_puts_the_files_back()
    {
        var (a, _) = RegisterTwo();
        var before = LiveConfig();

        // 보관본이 깨져 있으면 쿠키까지 바꾸기 전에 실패한다
        var saved = Path.Combine(_store.DataDir, "accounts", a.Id, "config.json");
        File.WriteAllText(saved, "not json");

        Assert.ThrowsAny<Exception>(() => _store.Switch(a.Id, Closed));

        Assert.Equal(before, LiveConfig());
        Assert.Equal("cookies-b", LiveCookies());
        Assert.Equal(UuidB, _store.Current().Uuid);
    }

    [Fact]
    public void Backups_keep_only_the_latest_ten()
    {
        var (a, b) = RegisterTwo();

        for (var i = 0; i < 7; i++)
        {
            _store.Switch(a.Id, Closed);
            _store.Switch(b.Id, Closed);
        }

        Assert.Equal(10, Directory.GetDirectories(Path.Combine(_store.DataDir, "backups")).Length);
    }

    [Fact]
    public void Remove_deletes_the_saved_sign_in()
    {
        var (a, _) = RegisterTwo();
        var dir = Path.Combine(_store.DataDir, "accounts", a.Id);
        Assert.True(Directory.Exists(dir));

        _store.Remove(a.Id);

        Assert.False(Directory.Exists(dir));
        Assert.DoesNotContain(a, _store.Accounts);
    }

    // ───────────── 설정 저널 ─────────────

    private void WriteJournal(string data, string writtenOver) =>
        File.WriteAllText(_files.JournalPath, $"{ClaudeJournal.Digest(Encoding.UTF8.GetBytes(data))} {writtenOver} .\n{data}");

    [Fact]
    public void Journal_written_over_the_current_config_is_applied_before_the_switch()
    {
        var (a, _) = RegisterTwo();
        var newer = LiveConfig().Replace("ko-KR", "en-US");
        WriteJournal(newer, ClaudeJournal.Digest(File.ReadAllBytes(_files.ConfigPath)));

        _store.Switch(a.Id, Closed);

        var config = JsonEntries.Parse(File.ReadAllBytes(_files.ConfigPath));
        Assert.Equal("\"en-US\"", config.GetRaw("locale"));
        Assert.Equal(UuidA, config.GetString("lastKnownAccountUuid"));
        Assert.False(File.Exists(_files.JournalPath));
    }

    [Fact]
    public void Journal_written_over_another_config_is_dropped()
    {
        var (a, _) = RegisterTwo();
        WriteJournal(LiveConfig().Replace("ko-KR", "en-US"), ClaudeJournal.Digest("something else"u8.ToArray()));

        _store.Switch(a.Id, Closed);

        Assert.Equal("\"ko-KR\"", JsonEntries.Parse(File.ReadAllBytes(_files.ConfigPath)).GetRaw("locale"));
        Assert.False(File.Exists(_files.JournalPath));
    }

    [Fact]
    public void Journal_in_an_unknown_form_calls_the_switch_off()
    {
        var (a, _) = RegisterTwo();
        var before = LiveConfig();
        File.WriteAllText(_files.JournalPath, "v2 header we do not know\n{}");

        Assert.Throws<ClaudeAbortException>(() => _store.Switch(a.Id, Closed));

        Assert.Equal(before, LiveConfig());
        Assert.True(File.Exists(_files.JournalPath));
    }

    [Fact]
    public void Journal_with_an_unknown_sign_in_entry_calls_the_switch_off()
    {
        var (a, _) = RegisterTwo();
        var before = LiveConfig();
        WriteJournal("{\"oauth:tokenCacheV3\": \"new\"}", ClaudeJournal.Digest("something else"u8.ToArray()));

        // Claude 를 끄기 전에 미리 가려낸다
        Assert.Throws<ClaudeAbortException>(() => _store.PrepareSwitch(a.Id));
        Assert.Equal(before, LiveConfig());
    }

    [Fact]
    public void Failure_after_applying_the_journal_puts_the_journal_back_too()
    {
        var (a, _) = RegisterTwo();
        var before = LiveConfig();
        WriteJournal(before.Replace("ko-KR", "en-US"), ClaudeJournal.Digest(File.ReadAllBytes(_files.ConfigPath)));
        var journal = File.ReadAllText(_files.JournalPath);
        File.WriteAllText(Path.Combine(_store.DataDir, "accounts", a.Id, "config.json"), "not json");

        Assert.ThrowsAny<Exception>(() => _store.Switch(a.Id, Closed));

        Assert.Equal(before, LiveConfig());
        Assert.Equal(journal, File.ReadAllText(_files.JournalPath));
    }

    // ───────────── 사용량 · 계정 정보 ─────────────

    [Fact]
    public void Bearer_reads_the_saved_sign_in_of_an_account_that_is_not_signed_in()
    {
        var (a, b) = RegisterTwo();

        Assert.Equal("token-a", _store.Bearer(a)?.Token);
        Assert.Equal("token-b", _store.Bearer(b)?.Token);
        Assert.Equal("token-b", _store.LiveBearer(UuidB)?.Token);
        Assert.Null(_store.LiveBearer(UuidA));
    }

    [Fact]
    public void Stamp_changes_when_Claude_renews_the_tokens_of_the_signed_in_account()
    {
        var (a, b) = RegisterTwo();
        var liveBefore = _store.Stamp(b);
        var savedBefore = _store.Stamp(a);

        SignIn(UuidB, "token-b-renewed", "cookies-b");

        Assert.NotEqual(liveBefore, _store.Stamp(b));
        Assert.Equal(savedBefore, _store.Stamp(a));
    }

    [Fact]
    public async Task Usage_is_asked_with_each_accounts_own_token()
    {
        var (a, b) = RegisterTwo();
        var now = Later.AddDays(-1);
        var asked = new List<string>();
        var monitor = new UsageMonitor(
            new UsageSource(
                () => _store.Accounts,
                _store.Stamp,
                _store.Bearer,
                bearer =>
                {
                    asked.Add(bearer.Token);
                    return Task.FromResult(new UsageResponse(200, Encoding.UTF8.GetBytes(
                        $$$"""{"five_hour":{"utilization":42.4,"resets_at":"{{{now.AddHours(2):O}}}"},"seven_day":{"utilization":18,"resets_at":{{{now.AddDays(3).ToUnixTimeSeconds()}}}},"limits":[]}"""), null));
                },
                UsageFormat.ParseClaude),
            () => now);

        await monitor.RefreshAsync(b.Id, force: false);

        Assert.Equal(["token-a", "token-b"], asked);
        var usage = monitor.Get(a.Id);
        Assert.Equal(UsageState.Ok, usage?.State);
        Assert.Equal(42.4, usage?.Primary?.UsedPercent);
        Assert.Equal(now.AddHours(2), usage?.Primary?.ResetAt);
        Assert.Equal(now.AddDays(3).ToUnixTimeSeconds(), usage?.Secondary?.ResetAt?.ToUnixTimeSeconds());
        Assert.StartsWith("5시간 42%", UsageFormat.Describe(usage, now));
        Assert.Equal("5시간 42%  ·  주간 18%", UsageFormat.Describe(usage, now, withReset: false));
    }

    [Fact]
    public async Task Expired_token_is_not_sent()
    {
        File.WriteAllText(_files.ConfigPath, Config(UuidA, TokenCache(UuidA, "token-a", Later.AddDays(-30))));
        var a = _store.Register(UuidA, null, "A");
        var asked = 0;
        var monitor = new UsageMonitor(
            new UsageSource(() => _store.Accounts, _store.Stamp, _store.Bearer, _ =>
            {
                asked++;
                return Task.FromResult(new UsageResponse(200, "{}"u8.ToArray(), null));
            }, UsageFormat.ParseClaude),
            () => Later);

        await monitor.RefreshAsync(a.Id, force: false);

        Assert.Equal(0, asked);
        Assert.Equal(UsageState.Expired, monitor.Get(a.Id)?.State);
    }

    [Fact]
    public void ParseClaude_leaves_out_a_limit_the_account_does_not_have()
    {
        var windows = UsageFormat.ParseClaude("""{"five_hour":null,"seven_day":{"utilization":null,"resets_at":null}}"""u8.ToArray(), Later);

        Assert.Equal(new UsageWindows(null, null), windows);
        Assert.Null(UsageFormat.ParseClaude("[]"u8.ToArray(), Later));
    }

    [Fact]
    public void ParseClaude_reads_the_limit_of_one_model()
    {
        var weekly = Later.AddDays(2);
        var json = $$$"""
            {"five_hour":{"utilization":10,"resets_at":"{{{Later.AddHours(3):O}}}"},
             "seven_day":{"utilization":28,"resets_at":"{{{weekly:O}}}"},
             "limits":[
              {"kind":"session","group":"session","percent":10,"resets_at":"{{{Later.AddHours(3):O}}}","scope":null},
              {"kind":"weekly_all","group":"weekly","percent":28,"resets_at":"{{{weekly:O}}}","scope":null},
              {"kind":"weekly_scoped","group":"weekly","percent":47,"percent_precise":46.9,"resets_at":"{{{weekly:O}}}",
               "scope":{"model":{"id":null,"display_name":"Fable"},"surface":null}},
              {"kind":"weekly_scoped","group":"weekly","percent":5,"resets_at":null,"scope":{"model":null,"surface":"x"}}]}
            """;

        var windows = UsageFormat.ParseClaude(Encoding.UTF8.GetBytes(json), Later)!.Value;

        var fable = Assert.Single(windows.Extra!);
        Assert.Equal(new UsageWindow(46.9, 7 * 24 * 3600, weekly, "Fable"), fable);

        // 초기화 시각이 주간 창과 같아 되풀이해 적지 않는다
        var snapshot = new UsageSnapshot(UsageState.Ok, windows.Primary, windows.Secondary, Later, windows.Extra);
        Assert.Equal("5시간 10%  ·  주간 28%  ·  Fable 주간 47%", UsageFormat.Describe(snapshot, Later, withReset: false));
        Assert.EndsWith("초기화)  ·  Fable 주간 47%", UsageFormat.Describe(snapshot, Later));

        // 초기화 시각이 다르면 적는다
        var other = snapshot with { Extra = [fable with { ResetAt = weekly.AddDays(1) }] };
        Assert.EndsWith("초기화)", UsageFormat.Describe(other, Later));
    }

    [Theory]
    [InlineData("""{"account":{"uuid":"u1","email":"a@example.com","display_name":"A"},"organization":{"organization_type":"claude_max"}}""", "Max")]
    [InlineData("""{"account":{"uuid":"u1","email":"a@example.com","has_claude_pro":true},"organization":{"organization_type":"other"}}""", "Pro")]
    [InlineData("""{"account":{"uuid":"u1","email":"a@example.com"}}""", null)]
    public void Profile_reads_the_plan(string json, string? plan)
    {
        var profile = ClaudeProfile.Parse(Encoding.UTF8.GetBytes(json));

        Assert.Equal("u1", profile?.Uuid);
        Assert.Equal("a@example.com", profile?.Email);
        Assert.Equal(plan, profile?.Plan);
    }

    [Fact]
    public void Profile_without_an_account_is_not_a_profile()
    {
        Assert.Null(ClaudeProfile.Parse("""{"error":"unauthorized"}"""u8.ToArray()));
        Assert.Null(ClaudeProfile.Parse("not json"u8.ToArray()));
    }

    // ───────────── 실행 파일 · 데이터 폴더 ─────────────

    [Theory]
    [InlineData(@"C:\Program Files\WindowsApps\Claude_19.39161.1.0_x64__pzs8sxrjxfjjc\app\Claude.exe", "Claude_pzs8sxrjxfjjc!Claude")]
    [InlineData(@"C:\Users\me\AppData\Local\AnthropicClaude\claude.exe", null)]
    public void App_id_is_made_from_the_store_install_folder(string exe, string? appId)
    {
        Assert.Equal(appId, ClaudeProcesses.AppIdFromPath(exe));
    }

    [Fact]
    public void Only_a_claude_exe_next_to_the_app_bundle_is_the_desktop_app()
    {
        var app = Directory.CreateDirectory(Path.Combine(_root, "app", "resources")).Parent!.FullName;
        File.WriteAllText(Path.Combine(app, "resources", "app.asar"), "");
        var cli = Directory.CreateDirectory(Path.Combine(_root, "claude-code")).FullName;

        Assert.True(ClaudeProcesses.IsDesktopApp(Path.Combine(app, "Claude.exe")));
        Assert.False(ClaudeProcesses.IsDesktopApp(Path.Combine(cli, "claude.exe")));
        Assert.False(ClaudeProcesses.IsDesktopApp(Path.Combine(app, "other.exe")));
    }
}

/// <summary>임시 폴더에 만든 가짜 Claude Code 설정 폴더만 쓴다. 실제 로그인 파일과 서버는 건드리지 않는다.</summary>
public sealed class ClaudeCodeTests : IDisposable
{
    private const string UuidA = "aaaaaaaa-0000-4000-8000-000000000001";
    private const string UuidB = "bbbbbbbb-0000-4000-8000-000000000002";
    private const string UuidDesktop = "dddddddd-0000-4000-8000-000000000009";

    private static readonly DateTimeOffset Later = new(2027, 1, 20, 0, 0, 0, TimeSpan.Zero);

    private readonly string _root = Path.Combine(Path.GetTempPath(), "ai-account-switcher-tests", Guid.NewGuid().ToString("N"));
    private readonly ClaudeCodeFiles _files;
    private readonly ClaudeCodeStore _store;
    private bool _closed = true;

    public ClaudeCodeTests()
    {
        _files = new ClaudeCodeFiles(Path.Combine(_root, ".claude"), Path.Combine(_root, ".claude.json"));
        Directory.CreateDirectory(_files.Dir);
        _store = new ClaudeCodeStore(Path.Combine(_root, "data"), () => _files);
    }

    public void Dispose() => Directory.Delete(_root, recursive: true);

    // ───────────── 가짜 자료 ─────────────

    // Claude Code 가 쓰는 모양(한 줄, 끝 줄바꿈 없음). MCP 토큰이 같은 파일에 있다.
    private static string Credentials(string access, string refresh, DateTimeOffset? expiresAt = null) =>
        "{\"claudeAiOauth\":{\"accessToken\":\"" + access + "\",\"refreshToken\":\"" + refresh + "\",\"expiresAt\":"
        + (expiresAt ?? Later).ToUnixTimeMilliseconds()
        + ",\"scopes\":[\"user:inference\",\"user:profile\"],\"subscriptionType\":\"max\"},"
        + "\"mcpOAuth\":{\"plugin:x|1\":{\"serverName\":\"x\",\"accessToken\":\"mcp-secret\"}}}";

    // Claude Code 가 쓰는 모양(두 칸 들여쓰기, 끝 줄바꿈 없음)의 .claude.json
    private static string Config(string? uuid, int startups = 48)
    {
        var lines = new List<string> { $"  \"numStartups\": {startups}" };
        if (uuid != null)
            lines.Add("  \"oauthAccount\": {\n    \"accountUuid\": \"" + uuid + "\",\n    \"emailAddress\": \"" + uuid[..1] + "@example.com\"\n  }");
        lines.Add("  \"projects\": {\n    \"C:/work\": {\n      \"allowedTools\": []\n    }\n  }");
        return "{\n" + string.Join(",\n", lines) + "\n}";
    }

    // 로그인하고, 서버가 누구인지 알려 준 것까지 흉내 낸다
    private Account SignIn(string uuid, string access, string refresh)
    {
        File.WriteAllText(_files.CredentialsPath, Credentials(access, refresh));
        File.WriteAllText(_files.ConfigPath, Config(uuid));
        var profile = new ClaudeProfile(uuid, uuid[..1] + "@example.com", null, "Max");
        _store.Identify(_store.Current().Login!.Stamp, profile);
        return _store.Register(uuid, profile);
    }

    private (Account A, Account B) RegisterTwo()
    {
        var a = SignIn(UuidA, "access-a", "refresh-a");
        _store.ClearLogin(() => _closed);
        _store.PendingAdd = false;
        var b = SignIn(UuidB, "access-b", "refresh-b");
        return (a, b);
    }

    private string CredentialsText => File.ReadAllText(_files.CredentialsPath);

    private string ConfigText => File.ReadAllText(_files.ConfigPath);

    // ───────────── 파일 모양 ─────────────

    [Theory]
    [InlineData("{\n  \"a\": 1,\n  \"b\": {\n    \"c\": [\n      1\n    ]\n  }\n}")]
    [InlineData("{\"a\":1,\"b\":{\"c\":[1]}}")]
    [InlineData("{\n\t\"a\": 1,\n\t\"b\": \"x\"\n}")]
    public void JsonEntries_writes_the_file_back_in_its_own_style(string text)
    {
        var bytes = Encoding.UTF8.GetBytes(text);

        Assert.Equal(bytes, JsonEntries.Parse(bytes, keepStyle: true).ToBytes());
    }

    // ───────────── 지금 로그인 ─────────────

    [Fact]
    public void Signed_out_file_is_no_login()
    {
        Assert.False(_store.IsInstalled);

        // Claude Code 는 로그아웃하면 항목을 지우지 않고 토큰만 비운다
        File.WriteAllText(_files.CredentialsPath, Credentials("", ""));

        Assert.True(_store.IsInstalled);
        Assert.Equal((null, null, null), _store.Current());
    }

    [Fact]
    public void Login_is_nobodys_until_the_server_names_it()
    {
        File.WriteAllText(_files.CredentialsPath, Credentials("access-a", "refresh-a"));
        File.WriteAllText(_files.ConfigPath, Config(UuidA));

        // 파일의 계정 표시는 데스크톱 앱도 고쳐 쓰므로 믿지 않는다
        var (login, uuid, account) = _store.Current();
        Assert.NotNull(login);
        Assert.Null(uuid);
        Assert.Null(account);
        Assert.Throws<InvalidOperationException>(_store.PrepareChange);
        Assert.Throws<InvalidOperationException>(() => _store.ClearLogin(() => _closed));
        Assert.Contains("access-a", CredentialsText);

        _store.Identify(login.Stamp, new ClaudeProfile(UuidA, "a@example.com", null, "Max"));

        Assert.Equal(UuidA, _store.Current().Uuid);
        Assert.Null(_store.Current().Account);
        var registered = _store.Register(UuidA, _store.SeenProfile);
        Assert.Equal("a@example.com", registered.Name);
        Assert.Same(registered, _store.Current().Account);
    }

    [Fact]
    public void Answer_for_an_older_login_is_dropped()
    {
        File.WriteAllText(_files.CredentialsPath, Credentials("access-a", "refresh-a"));
        var old = _store.Current().Login!.Stamp;
        File.WriteAllText(_files.CredentialsPath, Credentials("access-b", "refresh-b-longer"));

        _store.Identify(old, new ClaudeProfile(UuidA, null, null, null));

        Assert.Null(_store.Current().Uuid);
    }

    [Fact]
    public void Same_login_is_still_known_after_claude_code_renews_the_token()
    {
        var a = SignIn(UuidA, "access-a", "refresh-a");
        var before = _store.Stamp(a);

        File.WriteAllText(_files.CredentialsPath, Credentials("access-a-renewed", "refresh-a", Later.AddDays(1)));

        Assert.Same(a, _store.Current().Account);
        Assert.Equal("access-a-renewed", _store.Bearer(a)?.Token);
        Assert.NotEqual(before, _store.Stamp(a));
    }

    // ───────────── 전환 ─────────────

    [Fact]
    public void Add_account_keeps_the_login_and_clears_only_the_login_entries()
    {
        var a = SignIn(UuidA, "access-a", "refresh-a");

        _store.ClearLogin(() => _closed);

        Assert.True(_store.PendingAdd);
        Assert.Equal("{\"mcpOAuth\":{\"plugin:x|1\":{\"serverName\":\"x\",\"accessToken\":\"mcp-secret\"}}}", CredentialsText);
        Assert.Equal(Config(null), ConfigText);
        Assert.Equal((null, null, null), _store.Current());
        Assert.Equal("access-a", _store.Bearer(a)?.Token);
    }

    [Fact]
    public void Switch_swaps_the_login_and_leaves_the_rest_of_both_files()
    {
        var (a, b) = RegisterTwo();
        File.WriteAllText(_files.ConfigPath, Config(UuidB, startups: 77));

        _store.Switch(a.Id, () => _closed);

        Assert.Equal(Credentials("access-a", "refresh-a"), CredentialsText);
        Assert.Equal(Config(UuidA, startups: 77), ConfigText);
        Assert.Same(a, _store.Current().Account);

        _store.Switch(b.Id, () => _closed);

        Assert.Equal(Credentials("access-b", "refresh-b"), CredentialsText);
        Assert.Equal(Config(UuidB, startups: 77), ConfigText);
        Assert.Same(b, _store.Current().Account);
    }

    [Fact]
    public void Switch_keeps_the_token_claude_code_renewed_last()
    {
        var (a, b) = RegisterTwo();
        File.WriteAllText(_files.CredentialsPath, Credentials("access-b-renewed", "refresh-b-rotated"));
        _store.Identify(_store.Current().Login!.Stamp, new ClaudeProfile(UuidB, null, null, null));

        _store.Switch(a.Id, () => _closed);
        _store.Switch(b.Id, () => _closed);

        Assert.Equal(Credentials("access-b-renewed", "refresh-b-rotated"), CredentialsText);
    }

    [Fact]
    public void Account_info_written_by_the_desktop_app_is_not_kept_as_this_accounts()
    {
        var (a, b) = RegisterTwo();

        // 데스크톱 앱의 Code 탭이 자기 계정으로 고쳐 쓴 상태
        File.WriteAllText(_files.ConfigPath, Config(UuidDesktop));
        _store.Switch(a.Id, () => _closed);
        Assert.Equal(Config(UuidA), ConfigText);

        // B 의 표시는 보관된 적이 없으므로 지워서 Claude Code 가 다시 받게 한다
        File.WriteAllText(_files.ConfigPath, Config(UuidDesktop));
        _store.Switch(b.Id, () => _closed);
        Assert.Equal(Config(null), ConfigText);
        Assert.Same(b, _store.Current().Account);
    }

    [Fact]
    public void Switch_is_called_off_while_claude_code_runs()
    {
        var (a, b) = RegisterTwo();
        _closed = false;

        Assert.Throws<InvalidOperationException>(() => _store.Switch(a.Id, () => _closed));

        Assert.Equal(Credentials("access-b", "refresh-b"), CredentialsText);
        Assert.Same(b, _store.Current().Account);
    }

    [Fact]
    public void Switch_to_an_account_without_a_saved_login_is_refused_before_anything_closes()
    {
        var (a, _) = RegisterTwo();
        Directory.Delete(Path.Combine(_store.DataDir, "accounts", a.Id), recursive: true);

        Assert.Throws<InvalidOperationException>(() => _store.PrepareSwitch(a.Id));
        Assert.Throws<InvalidOperationException>(() => _store.Switch(a.Id, () => _closed));
        Assert.Equal(Credentials("access-b", "refresh-b"), CredentialsText);
    }

    [Fact]
    public void Failed_switch_puts_the_login_back()
    {
        var (a, b) = RegisterTwo();
        File.WriteAllText(_files.ConfigPath, "{ 쓰다 만 파일");

        Assert.ThrowsAny<System.Text.Json.JsonException>(() => _store.Switch(a.Id, () => _closed));

        Assert.Equal(Credentials("access-b", "refresh-b"), CredentialsText);
        Assert.Same(b, _store.Current().Account);
    }

    [Fact]
    public void Missing_config_file_is_not_created()
    {
        var (a, _) = RegisterTwo();
        File.Delete(_files.ConfigPath);

        _store.Switch(a.Id, () => _closed);

        Assert.Equal(Credentials("access-a", "refresh-a"), CredentialsText);
        Assert.False(File.Exists(_files.ConfigPath));
    }

    // ───────────── 보관 ─────────────

    [Fact]
    public void Saved_login_is_locked_and_removed_with_the_account()
    {
        var (a, b) = RegisterTwo();
        var saved = Path.Combine(_store.DataDir, "accounts", a.Id, "login.bin");

        Assert.DoesNotContain("refresh-a", Encoding.Latin1.GetString(File.ReadAllBytes(saved)));
        Assert.Equal("access-a", _store.Bearer(a)?.Token);
        Assert.Equal("access-b", _store.Bearer(b)?.Token);
        Assert.StartsWith("saved:", _store.Stamp(a));
        Assert.StartsWith("live:", _store.Stamp(b));

        _store.Remove(a.Id);

        Assert.False(File.Exists(saved));
        Assert.Equal([b], _store.Accounts);
        Assert.Equal(Credentials("access-b", "refresh-b"), CredentialsText);
    }

    [Fact]
    public void List_and_known_login_survive_a_restart()
    {
        var (a, b) = RegisterTwo();

        var again = new ClaudeCodeStore(_store.DataDir, () => _files);

        Assert.Equal([a.Name, b.Name], again.Accounts.Select(x => x.Name));
        Assert.Equal(b.Id, again.Current().Account?.Id);
    }

    // ───────────── 프로세스 ─────────────

    [Fact]
    public void Claude_code_started_by_the_desktop_app_is_not_a_terminal_one()
    {
        var desktopData = Path.Combine(_root, "Claude-Data", "claude_x");

        Assert.True(ClaudeProcesses.IsTerminalPath(Path.Combine(_root, ".local", "bin", "claude.exe"), desktopData));
        Assert.True(ClaudeProcesses.IsTerminalPath(Path.Combine(_root, ".local", "bin", "claude.exe"), null));
        Assert.False(ClaudeProcesses.IsTerminalPath(Path.Combine(desktopData, "claude-code", "2.1.0", "claude.exe"), desktopData));
        Assert.False(ClaudeProcesses.IsTerminalPath(null, desktopData));
    }
}
