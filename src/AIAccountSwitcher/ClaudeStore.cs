using System.Security.Cryptography;
using System.Text;
using System.Text.Json;

namespace AIAccountSwitcher;

/// <summary>Claude 서버가 알려 준 계정 정보. 토큰이 누구 것인지 가려낸다.</summary>
internal sealed record ClaudeProfile(string Uuid, string? Email, string? Name, string? Plan)
{
    private static readonly string[] PlanTypes = ["max", "pro", "team", "enterprise"];

    /// <summary>응답 모양이 아니면 null.</summary>
    public static ClaudeProfile? Parse(byte[] json)
    {
        try
        {
            using var doc = JsonDocument.Parse(json);
            if (!TryObject(doc.RootElement, "account", out var account) || Text(account, "uuid") is not { Length: > 0 } uuid)
                return null;

            // 요금제는 조직 종류가 우선이고, 없으면 계정 표시를 본다
            string? plan = null;
            if (TryObject(doc.RootElement, "organization", out var org) && Text(org, "organization_type") is { } type)
            {
                var name = type.StartsWith("claude_", StringComparison.Ordinal) ? type["claude_".Length..] : type;
                if (PlanTypes.Contains(name))
                    plan = char.ToUpperInvariant(name[0]) + name[1..];
            }

            plan ??= Flag(account, "has_claude_max") ? "Max" : Flag(account, "has_claude_pro") ? "Pro" : null;
            return new ClaudeProfile(uuid, Text(account, "email"), Text(account, "display_name"), plan);
        }
        catch (JsonException)
        {
            return null;
        }
    }

    private static bool TryObject(JsonElement parent, string name, out JsonElement value) =>
        parent.TryGetProperty(name, out value) && value.ValueKind == JsonValueKind.Object;

    private static string? Text(JsonElement obj, string name) =>
        obj.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.String ? value.GetString() : null;

    private static bool Flag(JsonElement obj, string name) =>
        obj.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.True;
}

internal sealed class ClaudeState
{
    public List<Account> Accounts { get; set; } = [];
    public string? AppExe { get; set; }
    public string? AppId { get; set; }

    // 터미널 Claude Code 전용. 누구 것인지 확인한 로그인의 지문과 그 계정.
    public string? LiveStamp { get; set; }
    public string? LiveUuid { get; set; }
}

/// <summary>Claude 계정 목록의 공통 부분. 등록 · 이름 · 목록 파일을 맡는다.</summary>
internal abstract class ClaudeAccountList
{
    private const string StateFileName = "accounts.json";

    // 이름을 모르는 계정을 부를 때 쓰는 식별자 앞자리 수
    private const int ShortIdLength = 8;

    private static readonly JsonSerializerOptions JsonOptions = new() { WriteIndented = true };

    protected ClaudeAccountList(string dataDir)
    {
        DataDir = dataDir;
        Directory.CreateDirectory(Path.Combine(dataDir, "accounts"));
        State = LoadState();
    }

    public string DataDir { get; }
    public IReadOnlyList<Account> Accounts => State.Accounts;

    /// <summary>"새 계정 추가" 뒤 새 로그인이 나타나기를 기다리는 중인지.</summary>
    public bool PendingAdd { get; set; }

    /// <summary>등록 안 된 지금 로그인의 계정 정보. 서버에서 받아 오면 채운다.</summary>
    public ClaudeProfile? SeenProfile { get; set; }

    protected ClaudeState State { get; }

    /// <summary>지금 로그인한 계정을 목록에 올린다. 로그인은 다음 전환 때 보관한다.</summary>
    public Account Register(string uuid, ClaudeProfile? profile, string? name = null)
    {
        var account = Find(uuid);
        if (account == null)
        {
            var baseName = !string.IsNullOrWhiteSpace(name) ? name.Trim()
                : profile?.Email ?? profile?.Name ?? $"Claude 계정 {uuid[..Math.Min(ShortIdLength, uuid.Length)]}";
            account = new Account
            {
                Id = Guid.NewGuid().ToString("N"),
                Identity = uuid,
                Name = Account.UniqueName(State.Accounts, baseName, profile?.Plan),
            };
            State.Accounts.Add(account);
        }
        else if (!string.IsNullOrWhiteSpace(name))
        {
            account.Name = name.Trim();
        }

        if (profile != null)
            (account.Email, account.Plan) = (profile.Email, profile.Plan);
        SaveState();
        return account;
    }

    /// <summary>등록된 계정의 이메일 · 요금제를 새로 받은 값으로 맞춘다.</summary>
    public void UpdateProfile(ClaudeProfile profile)
    {
        if (Find(profile.Uuid) is not { } account || (account.Email == profile.Email && account.Plan == profile.Plan))
            return;
        (account.Email, account.Plan) = (profile.Email, profile.Plan);
        SaveState();
    }

    public void Rename(string id, string name)
    {
        if (string.IsNullOrWhiteSpace(name))
            throw new ArgumentException("이름이 비어 있습니다.", nameof(name));
        Get(id).Name = name.Trim();
        SaveState();
    }

    /// <summary>보관한 로그인만 지운다. 지금 로그인된 상태는 건드리지 않는다.</summary>
    public void Remove(string id)
    {
        var account = Get(id);
        if (Directory.Exists(ProfileDir(account.Id)))
            Directory.Delete(ProfileDir(account.Id), recursive: true);
        State.Accounts.Remove(account);
        SaveState();
    }

    protected Account? Find(string uuid) => State.Accounts.FirstOrDefault(a => a.Identity == uuid);

    protected Account Get(string id) =>
        State.Accounts.FirstOrDefault(a => a.Id == id) ?? throw new InvalidOperationException("등록되지 않은 계정입니다.");

    protected string ProfileDir(string id) => Path.Combine(DataDir, "accounts", id);

    protected void SaveState() => AccountStore.WriteAtomic(StatePath, JsonSerializer.SerializeToUtf8Bytes(State, JsonOptions));

    private string StatePath => Path.Combine(DataDir, StateFileName);

    private ClaudeState LoadState()
    {
        if (!File.Exists(StatePath))
            return new ClaudeState();

        try
        {
            return JsonSerializer.Deserialize<ClaudeState>(File.ReadAllBytes(StatePath), JsonOptions) ?? new ClaudeState();
        }
        catch (JsonException)
        {
            // 깨진 목록은 옆에 남겨 두고 빈 목록으로 시작한다
            File.Move(StatePath, Path.Combine(DataDir, "accounts.broken.json"), overwrite: true);
            return new ClaudeState();
        }
    }
}

/// <summary>
/// Claude 데스크톱 앱의 계정별 로그인(config.json 의 로그인 항목 + 쿠키 파일)을 보관하고 바꿔 끼운다.
/// 토큰은 Claude 가 잠근 그대로 옮기고, 풀어서 적지 않는다. 파일을 고치는 일은 모두 Claude 를 닫은 뒤에 한다.
/// </summary>
internal sealed class ClaudeStore : ClaudeAccountList
{
    private const string ProfileConfig = "config.json";

    // 전환 전에 떠 두는 사본을 이만큼만 남긴다
    private const int KeepBackups = 10;

    // 로그인이 바뀌었는지 가리는 해시의 길이(16진수 글자 수)
    private const int StampLength = 16;

    private readonly Func<ClaudeFiles?> _locate;
    private (string Path, DateTime Time, long Length) _liveStamp;
    private (string? Uuid, string? TokenCache) _live;

    public ClaudeStore(string dataDir, Func<ClaudeFiles?> locate)
        : base(dataDir)
    {
        _locate = locate;
    }

    /// <summary>Claude 데스크톱 앱의 데이터 폴더가 있는지. 없으면 Claude 기능을 감춘다.</summary>
    public bool IsInstalled => _locate() != null;

    /// <summary>마지막으로 본 Claude 앱의 실행 파일과 실행 ID. 다시 켤 때 쓴다.</summary>
    public (string? Exe, string? AppId) App => (State.AppExe, State.AppId);

    public void RememberApp(string? exe, string? appId)
    {
        if (exe == null || (State.AppExe == exe && State.AppId == appId))
            return;
        State.AppExe = exe;
        State.AppId = appId ?? State.AppId;
        SaveState();
    }

    /// <summary>지금 로그인한 계정의 식별자와, 등록된 계정이면 그 계정. 로그인이 없으면 둘 다 null.</summary>
    public (string? Uuid, Account? Account) Current()
    {
        var uuid = ReadLive().Uuid;
        return (uuid, uuid == null ? null : Find(uuid));
    }

    /// <summary>Claude 를 닫기 전에, 전환할 수 없는 경우를 미리 가려 예외를 던진다.</summary>
    public void PrepareSwitch(string id)
    {
        var target = Get(id);
        if (target.Identity != Current().Uuid && !File.Exists(Path.Combine(ProfileDir(target.Id), ProfileConfig)))
        {
            throw new InvalidOperationException(
                $"'{target.Name}' 계정의 보관된 로그인 정보가 없습니다.\n'새 Claude 계정 추가' 로 다시 로그인해 주세요.");
        }

        PrepareChange();
    }

    /// <summary>Claude 를 닫기 전에, 모르는 로그인 항목이 있는지 본다. 지금 못 읽는 파일은 닫은 뒤에 다시 본다.</summary>
    public void PrepareChange()
    {
        try
        {
            RequireFiles().CheckSignInKeys();
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or JsonException)
        {
            // Claude 가 쓰는 도중
        }
    }

    /// <summary>고른 계정의 로그인으로 바꾼다. Claude 를 닫은 뒤에 부른다.</summary>
    public void Switch(string id, Func<bool> closed)
    {
        var target = Get(id);
        var files = RequireFiles();
        Guarded(files, closed, active =>
        {
            if (active == target.Identity)
                return;

            // #01. Claude 가 꺼지면서 더한 항목이 있는지 다시 본다
            files.CheckSignInKeys();

            // #02. 떠나는 계정의 로그인을 보관하고, 고른 계정의 것을 넣는다
            SaveActive(files, active);
            RestoreProfile(files, ProfileDir(target.Id));
        });
    }

    /// <summary>지금 로그인을 보관한 뒤 지워, Claude 가 로그인 화면을 띄우게 한다. 로그아웃이 아니라 토큰은 살아 있다.</summary>
    public void ClearLogin(Func<bool> closed)
    {
        var files = RequireFiles();
        Guarded(files, closed, active =>
        {
            files.CheckSignInKeys();
            SaveActive(files, active);

            var config = JsonEntries.Parse(File.ReadAllBytes(files.ConfigPath));
            foreach (var key in ClaudeFiles.AuthKeys)
                config.Remove(key);
            foreach (var cookie in files.CookiePaths)
                File.Delete(cookie);
            AccountStore.WriteAtomic(files.ConfigPath, config.ToBytes());
        });
        PendingAdd = true;
    }

    /// <summary>사용량 조회에 쓸 그 계정의 토큰. 지금 로그인한 계정은 Claude 의 파일에서, 나머지는 보관본에서 꺼낸다.</summary>
    public BearerToken? Bearer(Account account)
    {
        var live = ReadLive();
        return account.Identity == live.Uuid
            ? Unlock(live.TokenCache, account.Identity)
            : Unlock(() => ReadTokenCache(Path.Combine(ProfileDir(account.Id), ProfileConfig)), account.Identity);
    }

    /// <summary>등록 안 된 지금 로그인의 토큰.</summary>
    public BearerToken? LiveBearer(string uuid)
    {
        var live = ReadLive();
        return live.Uuid == uuid ? Unlock(live.TokenCache, uuid) : null;
    }

    /// <summary>그 계정의 로그인이 바뀌면 달라지는 값.</summary>
    public string Stamp(Account account)
    {
        var live = ReadLive();
        if (account.Identity != live.Uuid)
            return $"saved:{account.SavedAt.UtcTicks}";

        var hash = SHA256.HashData(Encoding.UTF8.GetBytes(live.TokenCache ?? ""));
        return $"live:{Convert.ToHexString(hash)[..StampLength]}";
    }

    // ───────────── 전환의 안전 장치 ─────────────

    /// <summary>
    /// 사본을 뜨고, 남은 저널을 처리하고, change 로 파일을 고친다. 고치다 실패하면 사본으로 되돌린다.
    /// change 는 지금 로그인한 계정의 식별자(없으면 null)를 받는다.
    /// </summary>
    private void Guarded(ClaudeFiles files, Func<bool> closed, Action<string?> change)
    {
        var backup = Backup(files);
        try
        {
            // #01. 저널 처리. 그만둔 경우와 아무것도 안 바뀐 실패는 되돌릴 것이 없다.
            var applied = false;
            string? active;
            try
            {
                ClaudeJournal.Settle(files, closed, out applied);
                active = ReadActive(files);

                // 이제부터 Claude 의 파일을 고치므로 여전히 꺼져 있어야 한다
                if (!closed())
                    throw ClaudeJournal.ChangedError();
            }
            catch (Exception ex) when (ex is not ClaudeAbortException && applied)
            {
                RestoreOrBroken(files, backup, ex);
                throw;
            }

            // #02. 파일을 고친다. 실패하면 전환 전으로 되돌린다.
            try
            {
                change(active);
            }
            catch (Exception ex)
            {
                RestoreOrBroken(files, backup, ex);
                throw;
            }
        }
        finally
        {
            _liveStamp = default;
        }
    }

    // 되돌리기도 실패하면 로그인이 두 계정에 반씩 걸쳤을 수 있다. Claude 를 켜지 않게 따로 알린다.
    private void RestoreOrBroken(ClaudeFiles files, string backup, Exception cause)
    {
        var failed = new List<string>();
        foreach (var path in files.SnapshotPaths)
        {
            try
            {
                CopyOrRemove(Path.Combine(backup, Path.GetFileName(path)), path);
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
            {
                failed.Add(ex.Message);
            }
        }

        if (failed.Count > 0)
        {
            throw new ClaudeBrokenException(
                $"{cause.Message}\n\nClaude 의 파일을 되돌리는 것도 실패해 Claude 를 다시 켜지 않았습니다.\n전환 전 파일은 여기에 있습니다:\n{backup}",
                cause);
        }
    }

    private string Backup(ClaudeFiles files)
    {
        var root = Path.Combine(DataDir, "backups");
        var dir = Path.Combine(root, DateTime.Now.ToString("yyyyMMdd-HHmmss-fff"));
        foreach (var path in files.SnapshotPaths)
            CopyOrRemove(path, Path.Combine(dir, Path.GetFileName(path)));

        // 이름이 시각이라 이름순이 곧 오래된 순이다
        var old = Directory.GetDirectories(root).OrderBy(d => d, StringComparer.Ordinal).ToList();
        foreach (var stale in old.Take(Math.Max(0, old.Count - KeepBackups)))
            Directory.Delete(stale, recursive: true);
        return dir;
    }

    private void SaveActive(ClaudeFiles files, string? active)
    {
        if (active == null)
            return;

        // 등록 안 된 계정이면 자동으로 등록해 로그인을 잃지 않는다
        var account = Find(active) ?? Register(active, SeenProfile?.Uuid == active ? SeenProfile : null);
        var dir = ProfileDir(account.Id);
        var config = JsonEntries.Parse(File.ReadAllBytes(files.ConfigPath));
        var saved = new JsonEntries();
        foreach (var key in ClaudeFiles.AuthKeys)
        {
            if (config.GetRaw(key) is { } raw)
                saved.Set(key, raw);
        }

        AccountStore.WriteAtomic(Path.Combine(dir, ProfileConfig), saved.ToBytes());
        foreach (var cookie in files.CookiePaths)
            CopyOrRemove(cookie, Path.Combine(dir, Path.GetFileName(cookie)));

        account.SavedAt = DateTimeOffset.Now;
        SaveState();
    }

    private static void RestoreProfile(ClaudeFiles files, string dir)
    {
        var saved = JsonEntries.Parse(File.ReadAllBytes(Path.Combine(dir, ProfileConfig)));
        var config = JsonEntries.Parse(File.ReadAllBytes(files.ConfigPath));
        foreach (var key in ClaudeFiles.AuthKeys)
        {
            if (saved.GetRaw(key) is { } raw)
                config.Set(key, raw);
            else
                config.Remove(key);
        }

        foreach (var cookie in files.CookiePaths)
            CopyOrRemove(Path.Combine(dir, Path.GetFileName(cookie)), cookie);
        AccountStore.WriteAtomic(files.ConfigPath, config.ToBytes());
    }

    // 원본이 없으면 대상도 지운다. 사본이 가진 파일 그대로 되돌아가게 한다.
    private static void CopyOrRemove(string source, string target)
    {
        if (!File.Exists(source))
        {
            File.Delete(target);
            return;
        }

        Directory.CreateDirectory(Path.GetDirectoryName(target)!);
        var temp = target + ".switcher-tmp";
        File.Copy(source, temp, overwrite: true);
        File.Move(temp, target, overwrite: true);
    }

    // ───────────── 읽기 ─────────────

    // config.json 이 그대로면 지난번에 읽은 값을 쓴다. 쓰는 도중이라 못 읽으면 지난 값을 유지한다.
    private (string? Uuid, string? TokenCache) ReadLive()
    {
        try
        {
            if (_locate() is not { } files || !File.Exists(files.ConfigPath))
            {
                _liveStamp = default;
                return _live = default;
            }

            var info = new FileInfo(files.ConfigPath);
            var stamp = (files.ConfigPath, info.LastWriteTimeUtc, info.Length);
            if (stamp == _liveStamp)
                return _live;

            var config = JsonEntries.Parse(ReadShared(files.ConfigPath));
            var cache = config.GetString(ClaudeFiles.TokenCacheKey);
            var uuid = cache == null ? null : config.GetString(ClaudeFiles.AccountKey);
            _liveStamp = stamp;
            _live = (string.IsNullOrEmpty(uuid) ? null : uuid, cache);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or JsonException)
        {
            // 다음 차례에 다시 읽는다
        }

        return _live;
    }

    private static string? ReadActive(ClaudeFiles files)
    {
        if (!File.Exists(files.ConfigPath))
            return null;
        var config = JsonEntries.Parse(File.ReadAllBytes(files.ConfigPath));
        var uuid = config.Has(ClaudeFiles.TokenCacheKey) ? config.GetString(ClaudeFiles.AccountKey) : null;
        return string.IsNullOrEmpty(uuid) ? null : uuid;
    }

    private static string? ReadTokenCache(string configPath) =>
        File.Exists(configPath) ? JsonEntries.Parse(File.ReadAllBytes(configPath)).GetString(ClaudeFiles.TokenCacheKey) : null;

    private BearerToken? Unlock(string? tokenCache, string uuid) => Unlock(() => tokenCache, uuid);

    // 잠긴 토큰 묶음을 풀어 그 계정의 토큰을 고른다. 못 풀면 null.
    private BearerToken? Unlock(Func<string?> tokenCache, string uuid)
    {
        try
        {
            if (_locate() is not { } files || tokenCache() is not { } cache)
                return null;
            var key = ClaudeCrypto.LoadKey(files.LocalStatePath);
            return ClaudeCrypto.PickToken(ClaudeCrypto.Decrypt(key, cache), uuid);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or CryptographicException
                                       or JsonException or FormatException or KeyNotFoundException or InvalidOperationException)
        {
            return null;
        }
    }

    internal static byte[] ReadShared(string path)
    {
        using var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
        var buffer = new byte[stream.Length];
        stream.ReadExactly(buffer);
        return buffer;
    }

    // ───────────── 목록 ─────────────

    private ClaudeFiles RequireFiles() =>
        _locate() ?? throw new InvalidOperationException("Claude 데스크톱 앱의 데이터 폴더를 찾지 못했습니다.");
}
