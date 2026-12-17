using System.Buffers.Text;
using System.Text;
using System.Text.Json;
using Xunit;

namespace AIAccountSwitcher.Tests;

/// <summary>임시 폴더만 쓴다. 실제 Codex 로그인 파일은 건드리지 않는다.</summary>
public sealed class AccountStoreTests : IDisposable
{
    private readonly string _root = Path.Combine(Path.GetTempPath(), "ai-account-switcher-tests", Guid.NewGuid().ToString("N"));
    private readonly string _codexHome;
    private readonly string _dataDir;

    public AccountStoreTests()
    {
        _codexHome = Path.Combine(_root, "codex");
        _dataDir = Path.Combine(_root, "data");
        Directory.CreateDirectory(_codexHome);
    }

    public void Dispose() => Directory.Delete(_root, recursive: true);

    private string AuthPath => Path.Combine(_codexHome, "auth.json");

    private AccountStore NewStore() => new(_codexHome, _dataDir);

    // 가짜 토큰으로 auth.json 과 같은 모양을 만든다
    internal static byte[] MakeAuth(
        string email, string accountId, string refresh = "refresh-1", string plan = "plus", DateTimeOffset? accessExpiry = null)
    {
        var payload = JsonSerializer.Serialize(new Dictionary<string, object>
        {
            ["email"] = email,
            ["sub"] = "auth0|" + email,
            ["https://api.openai.com/auth"] = new Dictionary<string, object>
            {
                ["chatgpt_plan_type"] = plan,
                ["chatgpt_user_id"] = "user-" + email,
                ["chatgpt_account_id"] = accountId,
            },
        });
        var jwt = $"{Encode("{\"alg\":\"none\"}")}.{Encode(payload)}.signature";

        // 기한을 주면 access token 도 exp 를 가진 JWT 모양으로 만든다
        var access = accessExpiry is { } expiry
            ? $"{Encode("{\"alg\":\"none\"}")}.{Encode($"{{\"exp\":{expiry.ToUnixTimeSeconds()}}}")}.access-{email}"
            : "access-" + email;
        return JsonSerializer.SerializeToUtf8Bytes(new
        {
            auth_mode = "chatgpt",
            OPENAI_API_KEY = (string?)null,
            tokens = new { id_token = jwt, access_token = access, refresh_token = refresh, account_id = accountId },
            last_refresh = "2026-01-01T00:00:00Z",
        });

        static string Encode(string text) => Base64Url.EncodeToString(Encoding.UTF8.GetBytes(text));
    }

    [Fact]
    public void Parse_reads_email_plan_and_identity()
    {
        var info = AuthFile.Parse(MakeAuth("a@example.com", "acc-a", plan: "team"));

        Assert.NotNull(info);
        Assert.Equal("a@example.com", info.Email);
        Assert.Equal("team", info.Plan);
        Assert.Equal("a@example.com", info.Label);
    }

    [Fact]
    public void Parse_separates_workspaces_of_same_user()
    {
        var personal = AuthFile.Parse(MakeAuth("a@example.com", "acc-personal"));
        var team = AuthFile.Parse(MakeAuth("a@example.com", "acc-team"));

        Assert.NotEqual(personal!.Identity, team!.Identity);
    }

    [Fact]
    public void Parse_keeps_identity_when_tokens_refresh()
    {
        var before = AuthFile.Parse(MakeAuth("a@example.com", "acc-a", refresh: "refresh-1"));
        var after = AuthFile.Parse(MakeAuth("a@example.com", "acc-a", refresh: "refresh-2"));

        Assert.Equal(before!.Identity, after!.Identity);
    }

    [Fact]
    public void Parse_reads_api_key_login_without_exposing_key()
    {
        var json = Encoding.UTF8.GetBytes("{\"auth_mode\":\"apikey\",\"OPENAI_API_KEY\":\"sk-test-abcdwxyz\"}");

        var info = AuthFile.Parse(json);

        Assert.NotNull(info);
        Assert.StartsWith("apikey:", info.Identity);
        Assert.DoesNotContain("sk-test-abcd", info.Identity + info.Label);
    }

    [Theory]
    [InlineData("")]
    [InlineData("not json")]
    [InlineData("[]")]
    [InlineData("{\"tokens\":{}}")]
    public void Parse_returns_null_for_unknown_content(string text) =>
        Assert.Null(AuthFile.Parse(Encoding.UTF8.GetBytes(text)));

    [Fact]
    public void RegisterCurrent_without_login_throws()
    {
        Assert.Throws<InvalidOperationException>(() => NewStore().RegisterCurrent());
    }

    [Fact]
    public void RegisterCurrent_stores_encrypted_copy()
    {
        File.WriteAllBytes(AuthPath, MakeAuth("a@example.com", "acc-a", refresh: "secret-refresh-token"));
        var store = NewStore();

        var account = store.RegisterCurrent("회사");

        Assert.Equal("회사", account.Name);
        Assert.Same(account, store.Current().Account);
        foreach (var file in Directory.GetFiles(_dataDir, "*", SearchOption.AllDirectories))
            Assert.DoesNotContain("secret-refresh-token", Encoding.UTF8.GetString(File.ReadAllBytes(file)));
    }

    [Fact]
    public void RegisterCurrent_twice_keeps_one_account()
    {
        File.WriteAllBytes(AuthPath, MakeAuth("a@example.com", "acc-a"));
        var store = NewStore();

        store.RegisterCurrent();
        store.RegisterCurrent();

        Assert.Single(store.Accounts);
    }

    [Fact]
    public void Switch_restores_exact_login_file()
    {
        var authA = MakeAuth("a@example.com", "acc-a");
        var authB = MakeAuth("b@example.com", "acc-b");
        var store = NewStore();
        File.WriteAllBytes(AuthPath, authA);
        var a = store.RegisterCurrent();
        File.WriteAllBytes(AuthPath, authB);
        var b = store.RegisterCurrent();

        store.Switch(a.Id);

        Assert.Equal(authA, File.ReadAllBytes(AuthPath));
        Assert.Same(a, store.Current().Account);

        store.Switch(b.Id);

        Assert.Equal(authB, File.ReadAllBytes(AuthPath));
    }

    [Fact]
    public void Switch_saves_refreshed_tokens_of_account_being_left()
    {
        var store = NewStore();
        File.WriteAllBytes(AuthPath, MakeAuth("a@example.com", "acc-a", refresh: "refresh-1"));
        var a = store.RegisterCurrent();
        File.WriteAllBytes(AuthPath, MakeAuth("b@example.com", "acc-b"));
        var b = store.RegisterCurrent();
        store.Switch(a.Id);

        // Codex 가 A 계정으로 도는 동안 토큰을 갱신했다
        var refreshed = MakeAuth("a@example.com", "acc-a", refresh: "refresh-2");
        File.WriteAllBytes(AuthPath, refreshed);
        store.Switch(b.Id);
        store.Switch(a.Id);

        Assert.Equal(refreshed, File.ReadAllBytes(AuthPath));
    }

    [Fact]
    public void Switch_registers_unknown_current_login_instead_of_losing_it()
    {
        var store = NewStore();
        File.WriteAllBytes(AuthPath, MakeAuth("a@example.com", "acc-a"));
        var a = store.RegisterCurrent();
        var authC = MakeAuth("c@example.com", "acc-c");
        File.WriteAllBytes(AuthPath, authC);

        store.Switch(a.Id);

        Assert.Equal(2, store.Accounts.Count);
        var c = store.Accounts.Single(x => x.Email == "c@example.com");
        store.Switch(c.Id);
        Assert.Equal(authC, File.ReadAllBytes(AuthPath));
    }

    [Fact]
    public void Switch_without_current_login_still_works()
    {
        var authA = MakeAuth("a@example.com", "acc-a");
        var store = NewStore();
        File.WriteAllBytes(AuthPath, authA);
        var a = store.RegisterCurrent();
        File.Delete(AuthPath);

        store.Switch(a.Id);

        Assert.Equal(authA, File.ReadAllBytes(AuthPath));
    }

    [Fact]
    public void ClearLogin_then_new_login_is_registered_by_sync()
    {
        var store = NewStore();
        File.WriteAllBytes(AuthPath, MakeAuth("a@example.com", "acc-a"));

        store.ClearLogin();

        Assert.False(File.Exists(AuthPath));
        Assert.Single(store.Accounts);
        Assert.Equal(SyncEvent.None, store.Sync().Event);

        File.WriteAllBytes(AuthPath, MakeAuth("b@example.com", "acc-b"));
        var result = store.Sync();

        Assert.Equal(SyncEvent.Added, result.Event);
        Assert.Equal("b@example.com", result.Account!.Email);
        Assert.Equal(2, store.Accounts.Count);
        Assert.False(store.PendingAdd);
    }

    [Fact]
    public void ClearLogin_then_same_account_login_reports_already_registered()
    {
        var store = NewStore();
        File.WriteAllBytes(AuthPath, MakeAuth("a@example.com", "acc-a"));
        store.ClearLogin();

        File.WriteAllBytes(AuthPath, MakeAuth("a@example.com", "acc-a", refresh: "refresh-2"));
        var result = store.Sync();

        Assert.Equal(SyncEvent.AlreadyRegistered, result.Event);
        Assert.Single(store.Accounts);
    }

    [Fact]
    public void Sync_does_not_register_unknown_login_on_its_own()
    {
        var store = NewStore();
        File.WriteAllBytes(AuthPath, MakeAuth("a@example.com", "acc-a"));

        Assert.Equal(SyncEvent.None, store.Sync().Event);
        Assert.Empty(store.Accounts);
    }

    [Fact]
    public void Sync_saves_refreshed_tokens_of_registered_account()
    {
        var store = NewStore();
        File.WriteAllBytes(AuthPath, MakeAuth("a@example.com", "acc-a", refresh: "refresh-1"));
        var a = store.RegisterCurrent();
        var refreshed = MakeAuth("a@example.com", "acc-a", refresh: "refresh-2-longer");
        File.WriteAllBytes(AuthPath, refreshed);

        store.Sync();
        File.Delete(AuthPath);
        store.Switch(a.Id);

        Assert.Equal(refreshed, File.ReadAllBytes(AuthPath));
    }

    [Fact]
    public void Accounts_survive_restart()
    {
        var authA = MakeAuth("a@example.com", "acc-a");
        File.WriteAllBytes(AuthPath, authA);
        var id = NewStore().RegisterCurrent("회사").Id;
        File.Delete(AuthPath);

        var reopened = NewStore();
        reopened.Switch(id);

        Assert.Equal("회사", reopened.Accounts.Single().Name);
        Assert.Equal(authA, File.ReadAllBytes(AuthPath));
    }

    [Fact]
    public void Rename_and_remove_leave_current_login_untouched()
    {
        var authA = MakeAuth("a@example.com", "acc-a");
        File.WriteAllBytes(AuthPath, authA);
        var store = NewStore();
        var a = store.RegisterCurrent();

        store.Rename(a.Id, "  개인  ");
        Assert.Equal("개인", store.Accounts.Single().Name);

        store.Remove(a.Id);
        Assert.Empty(store.Accounts);
        Assert.Empty(Directory.GetFiles(Path.Combine(_dataDir, "accounts")));
        Assert.Equal(authA, File.ReadAllBytes(AuthPath));
    }

    [Fact]
    public void Same_email_in_two_workspaces_gets_distinct_names()
    {
        var store = NewStore();
        File.WriteAllBytes(AuthPath, MakeAuth("a@example.com", "acc-personal", plan: "plus"));
        store.RegisterCurrent();
        File.WriteAllBytes(AuthPath, MakeAuth("a@example.com", "acc-team", plan: "team"));
        store.RegisterCurrent();

        Assert.Equal(["a@example.com", "a@example.com (team)"], store.Accounts.Select(x => x.Name));
    }

    [Theory]
    [InlineData(@"C:\Program Files\WindowsApps\OpenAI.Codex_26.1212.5555.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe", nameof(CodexKind.DesktopApp))]
    [InlineData(@"C:\Program Files\WindowsApps\OpenAI.Codex_26.1212.5555.0_x64__2p2nqsd0c76g0\app\resources\codex.exe", nameof(CodexKind.DesktopChild))]
    [InlineData(@"C:\Program Files\WindowsApps\OpenAI.CodexPrimaryRuntime.v26-1215-218-0_26.1215.218.0_x64__3k8sg7r9htsxt\dependencies\node\bin\node.exe", nameof(CodexKind.DesktopChild))]
    [InlineData(@"C:\Users\someone\AppData\Local\Programs\OpenAI\Codex\bin\codex.exe", nameof(CodexKind.Cli))]
    [InlineData(@"C:\Program Files\WindowsApps\OpenAI.ChatGPT-Desktop_1.2025.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe", nameof(CodexKind.None))]
    [InlineData(@"D:\tools\AIAccountSwitcher.exe", nameof(CodexKind.None))]
    [InlineData(@"C:\Program Files\nodejs\node.exe", nameof(CodexKind.None))]
    public void Classify_recognizes_codex_processes_only(string path, string expected) =>
        Assert.Equal(expected, CodexProcesses.Classify(path).ToString());
}
