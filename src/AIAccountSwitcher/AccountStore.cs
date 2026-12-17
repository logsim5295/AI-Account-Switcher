using System.Security.Cryptography;
using System.Text.Json;

namespace AIAccountSwitcher;

/// <summary>보관함에 등록된 계정 하나. 토큰은 여기 없고 계정별 암호화 파일에 있다.</summary>
internal sealed class Account
{
    public string Id { get; set; } = "";
    public string Name { get; set; } = "";
    public string Identity { get; set; } = "";
    public string? Email { get; set; }
    public string? Plan { get; set; }
    public DateTimeOffset SavedAt { get; set; }

    /// <summary>목록에 없는 이름을 만든다. 겹치면 요금제나 번호를 붙인다.</summary>
    public static string UniqueName(IReadOnlyList<Account> accounts, string baseName, string? plan)
    {
        bool Exists(string name) => accounts.Any(a => string.Equals(a.Name, name, StringComparison.CurrentCultureIgnoreCase));

        if (!Exists(baseName))
            return baseName;
        if (!string.IsNullOrEmpty(plan) && !Exists($"{baseName} ({plan})"))
            return $"{baseName} ({plan})";

        for (var n = 2; ; n++)
        {
            if (!Exists($"{baseName} {n}"))
                return $"{baseName} {n}";
        }
    }
}

internal sealed class StoreState
{
    public List<Account> Accounts { get; set; } = [];
    public string? CodexAppId { get; set; }
}

internal enum SyncEvent { None, Added, AlreadyRegistered }

internal readonly record struct SyncResult(SyncEvent Event, Account? Account);

/// <summary>
/// 계정별 로그인 파일을 보관하고 Codex 의 auth.json 과 바꿔 끼운다.
/// Codex 는 로그인을 갱신하면서 옛 토큰을 무효로 만들기 때문에, 떠나는 계정의 파일은 늘 되저장한다.
/// </summary>
internal sealed class AccountStore
{
    private const string StateFileName = "accounts.json";
    private const string AuthFileName = "auth.json";

    // DPAPI 에 섞는 고정 값. 다른 프로그램이 같은 사용자로 만든 암호문과 구분한다.
    private static readonly byte[] Entropy = "CodexAccountSwitcher.v1"u8.ToArray();
    private static readonly JsonSerializerOptions JsonOptions = new() { WriteIndented = true };

    private readonly string _codexHome;
    private readonly StoreState _state;
    private (DateTime Time, long Length) _lastStamp;

    public AccountStore(string codexHome, string dataDir)
    {
        _codexHome = codexHome;
        DataDir = dataDir;
        Directory.CreateDirectory(Path.Combine(dataDir, "accounts"));
        _state = LoadState();
    }

    public string DataDir { get; }
    public string AuthPath => Path.Combine(_codexHome, AuthFileName);
    public IReadOnlyList<Account> Accounts => _state.Accounts;

    /// <summary>"새 계정 추가" 뒤 새 로그인이 나타나기를 기다리는 중인지.</summary>
    public bool PendingAdd { get; set; }

    /// <summary>마지막으로 본 Codex 데스크톱 앱의 실행 ID.</summary>
    public string? CodexAppId
    {
        get => _state.CodexAppId;
        set
        {
            if (_state.CodexAppId == value)
                return;
            _state.CodexAppId = value;
            SaveState();
        }
    }

    /// <summary>지금 auth.json 의 계정 정보와, 그것이 등록된 계정이면 그 계정.</summary>
    public (AuthInfo? Info, Account? Account) Current()
    {
        try
        {
            var bytes = ReadAuthBytes();
            var info = bytes == null ? null : AuthFile.Parse(bytes);
            return (info, info == null ? null : Find(info.Identity));
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            return (null, null);
        }
    }

    /// <summary>지금 로그인을 보관함에 등록한다. 이미 있으면 로그인 파일만 새로 담는다.</summary>
    public Account RegisterCurrent(string? name = null) =>
        SaveCurrent(name) ?? throw new InvalidOperationException("Codex 에 로그인된 계정이 없습니다.");

    /// <summary>고른 계정의 로그인으로 auth.json 을 바꾼다. Codex 를 닫은 뒤에 부른다.</summary>
    public void Switch(string id)
    {
        var target = Get(id);
        var blobPath = BlobPath(target.Id);
        if (!File.Exists(blobPath))
            throw new InvalidOperationException($"'{target.Name}' 계정의 보관된 로그인 정보가 없습니다. 다시 등록해 주세요.");

        // #01. 떠나는 계정의 로그인을 되저장한다. 등록 안 된 계정이면 자동으로 등록해 잃지 않는다.
        SaveCurrent();

        // #02. 고른 계정의 로그인 파일로 교체한다
        var bytes = ProtectedData.Unprotect(File.ReadAllBytes(blobPath), Entropy, DataProtectionScope.CurrentUser);
        WriteAtomic(AuthPath, bytes);
    }

    /// <summary>보관한 로그인 파일을 풀어 돌려준다. 없으면 null.</summary>
    public byte[]? LoadAuth(string id)
    {
        var blobPath = BlobPath(id);
        return File.Exists(blobPath)
            ? ProtectedData.Unprotect(File.ReadAllBytes(blobPath), Entropy, DataProtectionScope.CurrentUser)
            : null;
    }

    /// <summary>지금 로그인을 보관한 뒤 auth.json 을 치워 Codex 가 로그인 화면을 띄우게 한다.</summary>
    public void ClearLogin()
    {
        SaveCurrent();
        File.Delete(AuthPath);
        PendingAdd = true;
    }

    /// <summary>
    /// auth.json 이 바뀌었으면 보관함에 반영한다. 주기적으로 부른다.
    /// 등록된 계정이면 갱신된 토큰을 되저장하고, 새 계정 추가 대기 중이면 새 로그인을 등록한다.
    /// </summary>
    public SyncResult Sync()
    {
        try
        {
            // #01. 파일이 그대로면 아무것도 하지 않는다
            var file = new FileInfo(AuthPath);
            var stamp = file.Exists ? (file.LastWriteTimeUtc, file.Length) : default;
            if (stamp == _lastStamp)
                return default;

            // #02. 읽을 수 없으면(쓰는 도중 등) 다음 차례에 다시 본다
            var bytes = ReadAuthBytes();
            var info = bytes == null ? null : AuthFile.Parse(bytes);
            if (info == null)
            {
                if (bytes == null)
                    _lastStamp = stamp;
                return default;
            }

            _lastStamp = stamp;

            // #03. 등록된 계정이면 되저장, 아니면 추가 대기 중일 때만 등록
            var known = Find(info.Identity);
            if (known == null && !PendingAdd)
                return default;

            var saved = SaveCurrent();
            if (!PendingAdd)
                return new SyncResult(SyncEvent.None, saved);

            PendingAdd = false;
            return new SyncResult(known == null ? SyncEvent.Added : SyncEvent.AlreadyRegistered, saved);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            return default;
        }
    }

    public void Rename(string id, string name)
    {
        if (string.IsNullOrWhiteSpace(name))
            throw new ArgumentException("이름이 비어 있습니다.", nameof(name));
        Get(id).Name = name.Trim();
        SaveState();
    }

    /// <summary>보관한 로그인만 지운다. Codex 의 현재 로그인은 건드리지 않는다.</summary>
    public void Remove(string id)
    {
        var account = Get(id);
        File.Delete(BlobPath(account.Id));
        _state.Accounts.Remove(account);
        SaveState();
    }

    private Account? SaveCurrent(string? name = null)
    {
        // #01. 로그인 파일이 없으면 보관할 것이 없다
        var bytes = ReadAuthBytes();
        if (bytes == null)
            return null;

        // #02. 누구 것인지 모르는 파일은 잃지 않게 따로 둔다
        var info = AuthFile.Parse(bytes);
        if (info == null)
        {
            if (bytes.Length > 0)
                WriteBlob(Path.Combine(DataDir, "backups", $"unknown-{DateTime.Now:yyyyMMdd-HHmmss}.bin"), bytes);
            return null;
        }

        // #03. 계정을 찾거나 새로 만들어 로그인 파일을 담는다
        var account = Find(info.Identity);
        if (account == null)
        {
            account = new Account
            {
                Id = Guid.NewGuid().ToString("N"),
                Identity = info.Identity,
                Name = Account.UniqueName(_state.Accounts, string.IsNullOrWhiteSpace(name) ? info.Label : name.Trim(), info.Plan),
            };
            _state.Accounts.Add(account);
        }
        else if (!string.IsNullOrWhiteSpace(name))
        {
            account.Name = name.Trim();
        }

        account.Email = info.Email;
        account.Plan = info.Plan;
        account.SavedAt = DateTimeOffset.Now;
        WriteBlob(BlobPath(account.Id), bytes);
        SaveState();
        return account;
    }

    // 없으면 null, 잠겨서 못 읽으면 예외. 못 읽은 것을 "없음" 으로 보면 그 로그인을 잃는다.
    private byte[]? ReadAuthBytes()
    {
        try
        {
            using var stream = new FileStream(AuthPath, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            var buffer = new byte[stream.Length];
            stream.ReadExactly(buffer);
            return buffer;
        }
        catch (Exception ex) when (ex is FileNotFoundException or DirectoryNotFoundException)
        {
            return null;
        }
    }

    private Account? Find(string identity) => _state.Accounts.FirstOrDefault(a => a.Identity == identity);

    private Account Get(string id) =>
        _state.Accounts.FirstOrDefault(a => a.Id == id) ?? throw new InvalidOperationException("등록되지 않은 계정입니다.");

    private string BlobPath(string id) => Path.Combine(DataDir, "accounts", id + ".bin");

    private string StatePath => Path.Combine(DataDir, StateFileName);

    private static void WriteBlob(string path, byte[] plain) =>
        WriteAtomic(path, ProtectedData.Protect(plain, Entropy, DataProtectionScope.CurrentUser));

    // 임시 파일에 다 쓴 뒤 이름을 바꿔, 쓰다 만 파일이 남지 않게 한다
    internal static void WriteAtomic(string path, byte[] bytes)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        var temp = path + ".switcher-tmp";
        File.WriteAllBytes(temp, bytes);
        File.Move(temp, path, overwrite: true);
    }

    private StoreState LoadState()
    {
        if (!File.Exists(StatePath))
            return new StoreState();

        try
        {
            return JsonSerializer.Deserialize<StoreState>(File.ReadAllBytes(StatePath), JsonOptions) ?? new StoreState();
        }
        catch (JsonException)
        {
            // 깨진 목록은 옆에 남겨 두고 빈 목록으로 시작한다
            File.Move(StatePath, Path.Combine(DataDir, "accounts.broken.json"), overwrite: true);
            return new StoreState();
        }
    }

    private void SaveState() => WriteAtomic(StatePath, JsonSerializer.SerializeToUtf8Bytes(_state, JsonOptions));
}
