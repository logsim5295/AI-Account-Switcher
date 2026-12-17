using System.Security.Cryptography;
using System.Text;
using System.Text.Json;

namespace AIAccountSwitcher;

/// <summary>
/// 터미널 Claude Code 가 로그인을 두는 자리.
/// 토큰은 .credentials.json 의 claudeAiOauth 항목, 계정 표시는 .claude.json 의 oauthAccount 항목이다.
/// </summary>
internal sealed record ClaudeCodeFiles(string Dir, string ConfigPath)
{
    public const string LoginKey = "claudeAiOauth";
    public const string AccountKey = "oauthAccount";

    private const string ConfigDirVariable = "CLAUDE_CONFIG_DIR";
    private const string ConfigFileName = ".claude.json";

    public string CredentialsPath => Path.Combine(Dir, ".credentials.json");

    /// <summary>Claude Code 의 설정 폴더가 없는 PC 면 null.</summary>
    public static ClaudeCodeFiles? Find()
    {
        var home = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        var custom = Environment.GetEnvironmentVariable(ConfigDirVariable);
        var files = string.IsNullOrWhiteSpace(custom)
            ? new ClaudeCodeFiles(Path.Combine(home, ".claude"), Path.Combine(home, ConfigFileName))
            : new ClaudeCodeFiles(custom, Path.Combine(custom, ConfigFileName));
        return Directory.Exists(files.Dir) ? files : null;
    }
}

/// <summary>claudeAiOauth 항목 하나. Raw 는 파일에 적힌 글 그대로라 토큰이 들어 있다. 로그에 적지 않는다.</summary>
internal sealed record ClaudeCodeLogin(string Raw, string AccessToken, string RefreshToken, DateTimeOffset? ExpiresAt, string? Plan)
{
    // 지문으로 쓰는 해시의 길이(16진수 글자 수)
    private const int StampLength = 16;

    // 이보다 큰 밀리초 값은 날짜로 바꿀 수 없다
    private const long MaxUnixMs = 253_402_300_799_999;

    /// <summary>로그인이 바뀌면 달라지는 지문. 토큰을 새로 받아도 같은 로그인이면 되도록 갱신 토큰으로 만든다.</summary>
    public string Stamp => Hash(RefreshToken.Length > 0 ? RefreshToken : AccessToken);

    /// <summary>토큰을 새로 받을 때마다 달라지는 지문.</summary>
    public string AccessStamp => Hash(AccessToken);

    public BearerToken? Bearer => AccessToken.Length > 0 ? new BearerToken(AccessToken, null, ExpiresAt) : null;

    /// <summary>토큰이 없으면(로그아웃 상태) null.</summary>
    public static ClaudeCodeLogin? Parse(string? raw)
    {
        if (raw == null)
            return null;

        try
        {
            using var doc = JsonDocument.Parse(raw);
            var root = doc.RootElement;
            if (root.ValueKind != JsonValueKind.Object)
                return null;

            var access = Text(root, "accessToken") ?? "";
            var refresh = Text(root, "refreshToken") ?? "";
            if (access.Length == 0 && refresh.Length == 0)
                return null;

            DateTimeOffset? expires = root.TryGetProperty("expiresAt", out var at) && at.ValueKind == JsonValueKind.Number
                                      && at.TryGetInt64(out var ms) && ms is > 0 and <= MaxUnixMs
                ? DateTimeOffset.FromUnixTimeMilliseconds(ms)
                : null;
            var plan = Text(root, "subscriptionType");
            return new ClaudeCodeLogin(
                raw, access, refresh, expires, string.IsNullOrEmpty(plan) ? null : char.ToUpperInvariant(plan[0]) + plan[1..]);
        }
        catch (JsonException)
        {
            return null;
        }
    }

    private static string? Text(JsonElement obj, string name) =>
        obj.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.String ? value.GetString() : null;

    private static string Hash(string text) => Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(text)))[..StampLength];
}

/// <summary>
/// 터미널 Claude Code 의 계정별 로그인을 보관하고 바꿔 끼운다. 보관본은 Windows 사용자 계정으로 잠근다.
/// 로그인 파일에는 계정 이름이 없어, 누구 것인지는 서버에 물어 확인한 것만 믿는다.
/// </summary>
internal sealed class ClaudeCodeStore : ClaudeAccountList
{
    private const string LoginFile = "login.bin";

    // Claude Code 가 같은 파일을 고쳐 쓰는 중이면 이만큼 다시 해 본다
    private const int WriteAttempts = 5;
    private static readonly TimeSpan RetryPause = TimeSpan.FromMilliseconds(100);
    private static readonly TimeSpan LockWait = TimeSpan.FromSeconds(2);
    private static readonly TimeSpan LockPoll = TimeSpan.FromMilliseconds(50);

    private static readonly byte[] Entropy = Encoding.UTF8.GetBytes("AIAccountSwitcher.ClaudeCode.v1");

    private readonly Func<ClaudeCodeFiles?> _locate;
    private (string Path, DateTime Time, long Length) _liveStamp;
    private ClaudeCodeLogin? _live;

    public ClaudeCodeStore(string dataDir, Func<ClaudeCodeFiles?> locate)
        : base(dataDir)
    {
        _locate = locate;
    }

    /// <summary>터미널 Claude Code 에 로그인한 적이 있는지. 없으면 Claude Code 구역을 감춘다.</summary>
    public bool IsInstalled => _locate() is { } files && (File.Exists(files.CredentialsPath) || Accounts.Count > 0);

    /// <summary>지금 로그인과, 누구 것인지 확인됐으면 그 식별자와 등록된 계정. 확인 전에는 Uuid 가 null 이다.</summary>
    public (ClaudeCodeLogin? Login, string? Uuid, Account? Account) Current()
    {
        var login = ReadLive();
        var uuid = login != null && login.Stamp == State.LiveStamp ? State.LiveUuid : null;
        return (login, uuid, uuid == null ? null : Find(uuid));
    }

    /// <summary>서버가 알려 준 계정을 그 지문의 로그인에 붙인다. 그사이 로그인이 바뀌었으면 버린다.</summary>
    public void Identify(string stamp, ClaudeProfile profile)
    {
        if (ReadLive()?.Stamp != stamp)
            return;

        SeenProfile = profile;
        (State.LiveStamp, State.LiveUuid) = (stamp, profile.Uuid);
        SaveState();
        UpdateProfile(profile);
    }

    /// <summary>Claude Code 를 닫기 전에, 전환할 수 없는 경우를 미리 가려 예외를 던진다.</summary>
    public void PrepareSwitch(string id)
    {
        var target = Get(id);
        PrepareChange();
        if (target.Identity != Current().Uuid && !File.Exists(LoginPath(target.Id)))
        {
            throw new InvalidOperationException(
                $"'{target.Name}' 계정의 보관된 로그인 정보가 없습니다.\n'새 Claude Code 계정 추가' 로 다시 로그인해 주세요.");
        }
    }

    /// <summary>누구 것인지 모르는 로그인은 보관할 수 없어 덮어쓰지 않는다.</summary>
    public void PrepareChange()
    {
        var (login, uuid, _) = Current();
        if (login != null && uuid == null)
        {
            throw new InvalidOperationException(
                "지금 터미널 Claude Code 의 로그인이 어느 계정인지 아직 확인하지 못했습니다.\n"
                + "터미널에서 claude 를 한 번 실행한 뒤 다시 해 주세요.");
        }
    }

    /// <summary>고른 계정의 로그인으로 바꾼다. Claude Code 를 닫은 뒤에 부른다.</summary>
    public void Switch(string id, Func<bool> closed)
    {
        var target = Get(id);
        Change(closed, (files, login, uuid) =>
        {
            if (uuid == target.Identity)
                return;

            var saved = LoadSaved(target.Id)
                        ?? throw new InvalidOperationException($"'{target.Name}' 계정의 보관된 로그인 정보가 없습니다.");
            SaveActive(files, login, uuid);
            Replace(files, saved.Login, saved.Account);
            (State.LiveStamp, State.LiveUuid) = (ClaudeCodeLogin.Parse(saved.Login)?.Stamp, target.Identity);
            SaveState();
        });
    }

    /// <summary>지금 로그인을 보관한 뒤 지워, Claude Code 가 로그인을 다시 받게 한다. 로그아웃이 아니라 토큰은 살아 있다.</summary>
    public void ClearLogin(Func<bool> closed)
    {
        Change(closed, (files, login, uuid) =>
        {
            SaveActive(files, login, uuid);
            Replace(files, null, null);
            (State.LiveStamp, State.LiveUuid) = (null, null);
            SaveState();
        });
        PendingAdd = true;
    }

    /// <summary>사용량 조회에 쓸 그 계정의 토큰. 지금 로그인한 계정은 Claude Code 의 파일에서, 나머지는 보관본에서 꺼낸다.</summary>
    public BearerToken? Bearer(Account account)
    {
        try
        {
            var (login, uuid, _) = Current();
            return uuid == account.Identity ? login?.Bearer : ClaudeCodeLogin.Parse(LoadSaved(account.Id)?.Login)?.Bearer;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or CryptographicException or JsonException)
        {
            return null;
        }
    }

    /// <summary>그 계정의 로그인이 바뀌면 달라지는 값.</summary>
    public string Stamp(Account account)
    {
        var (login, uuid, _) = Current();
        return uuid == account.Identity && login != null ? $"live:{login.AccessStamp}" : $"saved:{account.SavedAt.UtcTicks}";
    }

    // ───────────── 바꾸기 ─────────────

    private void Change(Func<bool> closed, Action<ClaudeCodeFiles, ClaudeCodeLogin?, string?> change)
    {
        var files = _locate() ?? throw new InvalidOperationException("Claude Code 의 설정 폴더를 찾지 못했습니다.");
        _liveStamp = default;
        try
        {
            PrepareChange();
            var (login, uuid, _) = Current();

            // 켜진 Claude Code 는 토큰을 새로 받으면서 옛 계정 값으로 덮어쓴다
            if (!closed())
                throw new InvalidOperationException("Claude Code 가 다시 실행돼 전환을 그만두었습니다.");
            change(files, login, uuid);
        }
        finally
        {
            _liveStamp = default;
        }
    }

    private void SaveActive(ClaudeCodeFiles files, ClaudeCodeLogin? login, string? uuid)
    {
        if (login == null || uuid == null)
            return;

        // 등록 안 된 계정이면 자동으로 등록해 로그인을 잃지 않는다
        var account = Find(uuid) ?? Register(uuid, SeenProfile?.Uuid == uuid ? SeenProfile : null);
        var saved = new JsonEntries();
        saved.Set(ClaudeCodeFiles.LoginKey, login.Raw);

        // 계정 표시는 데스크톱 앱의 Code 탭도 고쳐 쓴다. 이 계정 것일 때만 보관하고, 아니면 전에 보관한 것을 둔다.
        if ((ReadAccountInfo(files, uuid) ?? LoadSaved(account.Id)?.Account) is { } info)
            saved.Set(ClaudeCodeFiles.AccountKey, info);

        AccountStore.WriteAtomic(LoginPath(account.Id), ProtectedData.Protect(saved.ToBytes(), Entropy, DataProtectionScope.CurrentUser));
        account.SavedAt = DateTimeOffset.Now;
        account.Plan ??= login.Plan;
        SaveState();
    }

    // 로그인 항목과 계정 표시 항목만 바꾼다. 같은 파일의 다른 항목(MCP 토큰, 설정)은 그대로 둔다.
    private static void Replace(ClaudeCodeFiles files, string? login, string? account)
    {
        string? before = null;
        EditJson(files.CredentialsPath, create: login != null, entries =>
        {
            before = entries.GetRaw(ClaudeCodeFiles.LoginKey);
            SetOrRemove(entries, ClaudeCodeFiles.LoginKey, login);
        });

        try
        {
            EditJson(files.ConfigPath, create: false, entries => SetOrRemove(entries, ClaudeCodeFiles.AccountKey, account));
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or JsonException)
        {
            // 반만 바뀐 채로 두지 않는다
            EditJson(files.CredentialsPath, create: true, entries => SetOrRemove(entries, ClaudeCodeFiles.LoginKey, before));
            throw;
        }
    }

    private static void SetOrRemove(JsonEntries entries, string name, string? raw)
    {
        if (raw == null)
            entries.Remove(name);
        else
            entries.Set(name, raw);
    }

    /// <summary>
    /// JSON 파일의 항목 몇 개만 고친다. Claude Code 와 데스크톱 앱의 Code 탭이 같은 파일을 수시로 고쳐 쓰므로,
    /// 읽은 뒤에 파일이 바뀌었으면 처음부터 다시 한다.
    /// </summary>
    private static void EditJson(string path, bool create, Action<JsonEntries> edit)
    {
        for (var attempt = 1; ; attempt++)
        {
            try
            {
                // #01. Claude Code 가 쓰는 중이라는 표시가 사라지기를 잠깐 기다린다
                WaitUnlocked(path);
                var before = File.Exists(path) ? ClaudeStore.ReadShared(path) : null;
                if (before == null && !create)
                    return;

                // #02. 읽은 모양 그대로 두고 항목만 고친다
                var entries = before == null ? new JsonEntries() : JsonEntries.Parse(before, keepStyle: true);
                edit(entries);
                var after = entries.ToBytes();
                if (before != null && before.AsSpan().SequenceEqual(after))
                    return;

                // #03. 그사이 바뀌지 않았을 때만 적는다
                var now = File.Exists(path) ? ClaudeStore.ReadShared(path) : null;
                if ((before == null) != (now == null) || (before != null && !before.AsSpan().SequenceEqual(now)))
                    throw new IOException($"다른 프로그램이 파일을 고치는 중입니다: {path}");
                AccountStore.WriteAtomic(path, after);
                return;
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or JsonException && attempt < WriteAttempts)
            {
                Thread.Sleep(RetryPause);
            }
        }
    }

    private static void WaitUnlocked(string path)
    {
        var mark = path + ".lock";
        var until = DateTime.UtcNow + LockWait;
        while ((Directory.Exists(mark) || File.Exists(mark)) && DateTime.UtcNow < until)
            Thread.Sleep(LockPoll);
    }

    // ───────────── 읽기 ─────────────

    // 파일이 그대로면 지난번에 읽은 값을 쓴다. 쓰는 도중이라 못 읽으면 지난 값을 유지한다.
    private ClaudeCodeLogin? ReadLive()
    {
        try
        {
            if (_locate() is not { } files || !File.Exists(files.CredentialsPath))
            {
                _liveStamp = default;
                return _live = null;
            }

            var info = new FileInfo(files.CredentialsPath);
            var stamp = (files.CredentialsPath, info.LastWriteTimeUtc, info.Length);
            if (stamp == _liveStamp)
                return _live;

            var entries = JsonEntries.Parse(ClaudeStore.ReadShared(files.CredentialsPath));
            _live = ClaudeCodeLogin.Parse(entries.GetRaw(ClaudeCodeFiles.LoginKey));
            _liveStamp = stamp;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or JsonException)
        {
            // 다음 차례에 다시 읽는다
        }

        return _live;
    }

    // .claude.json 의 계정 표시가 그 계정 것이면 적힌 글 그대로 돌려준다
    private static string? ReadAccountInfo(ClaudeCodeFiles files, string uuid)
    {
        try
        {
            if (!File.Exists(files.ConfigPath)
                || JsonEntries.Parse(ClaudeStore.ReadShared(files.ConfigPath)).GetRaw(ClaudeCodeFiles.AccountKey) is not { } raw)
                return null;

            using var doc = JsonDocument.Parse(raw);
            return doc.RootElement.ValueKind == JsonValueKind.Object
                   && doc.RootElement.TryGetProperty("accountUuid", out var owner)
                   && owner.ValueKind == JsonValueKind.String && owner.GetString() == uuid
                ? raw
                : null;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or JsonException)
        {
            return null;
        }
    }

    private (string Login, string? Account)? LoadSaved(string id)
    {
        var path = LoginPath(id);
        if (!File.Exists(path))
            return null;

        var saved = JsonEntries.Parse(ProtectedData.Unprotect(File.ReadAllBytes(path), Entropy, DataProtectionScope.CurrentUser));
        return saved.GetRaw(ClaudeCodeFiles.LoginKey) is { } login ? (login, saved.GetRaw(ClaudeCodeFiles.AccountKey)) : null;
    }

    private string LoginPath(string id) => Path.Combine(ProfileDir(id), LoginFile);
}
