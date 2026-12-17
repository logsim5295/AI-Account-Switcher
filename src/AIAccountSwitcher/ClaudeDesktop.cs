using System.Security.Cryptography;
using System.Text;
using System.Text.Encodings.Web;
using System.Text.Json;

namespace AIAccountSwitcher;

/// <summary>전환을 그만둔 경우. Claude 의 파일은 바꾸지 않았거나, 되돌리면 안 되는 상태다.</summary>
internal sealed class ClaudeAbortException(string message) : Exception(message);

/// <summary>전환이 실패했고 파일을 되돌리지도 못한 경우. Claude 를 다시 켜면 안 된다.</summary>
internal sealed class ClaudeBrokenException(string message, Exception inner) : Exception(message, inner);

/// <summary>Claude 데스크톱 앱의 데이터 폴더와 그 안의 로그인 관련 파일 자리.</summary>
internal sealed record ClaudeFiles(string Dir)
{
    /// <summary>config.json 에서 로그인한 계정에 딸린 항목. 나머지는 계정과 상관없는 앱 상태다.</summary>
    public static readonly string[] AuthKeys = ["oauth:tokenCache", "oauth:tokenCacheV2", "lastKnownAccountUuid"];

    public const string TokenCacheKey = "oauth:tokenCacheV2";
    public const string AccountKey = "lastKnownAccountUuid";

    // 모르는 로그인 항목을 가려내는 이름 머리
    private const string TokenCachePrefix = "oauth:tokenCache";

    public string ConfigPath => Path.Combine(Dir, "config.json");
    public string JournalPath => ConfigPath + ".journal";
    public string LocalStatePath => Path.Combine(Dir, "Local State");

    /// <summary>claude.ai 웹 로그인이 담긴 쿠키 파일. 앱이 켜져 있는 동안은 잠겨 있다.</summary>
    public string[] CookiePaths
    {
        get
        {
            var network = Path.Combine(Dir, "Network");
            var folder = Directory.Exists(network) ? network : Dir;
            return [Path.Combine(folder, "Cookies"), Path.Combine(folder, "Cookies-journal")];
        }
    }

    /// <summary>전환 전에 통째로 떠 두는 파일들.</summary>
    public string[] SnapshotPaths => [ConfigPath, JournalPath, .. CookiePaths];

    /// <summary>
    /// 데이터 폴더를 찾는다. 스토어판은 버전에 따라 자리가 달라, config.json 이 가장 새것인 폴더를 고른다.
    /// 어디에도 config.json 이 없으면 null.
    /// </summary>
    public static ClaudeFiles? Find()
    {
        var local = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        var roaming = Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData);
        var candidates = new List<string>();
        candidates.AddRange(SubDirs(Path.Combine(local, "Packages"), "Claude_*")
            .Select(d => Path.Combine(d, "LocalCache", "Roaming", "Claude")));
        candidates.AddRange(SubDirs(Path.Combine(local, "Claude-Data"), "*"));
        candidates.Add(Path.Combine(roaming, "Claude"));
        return Newest(candidates);
    }

    internal static ClaudeFiles? Newest(IEnumerable<string> candidates)
    {
        var best = candidates
            .Select(dir => new FileInfo(Path.Combine(dir, "config.json")))
            .Where(file => file.Exists)
            .OrderByDescending(file => file.LastWriteTimeUtc)
            .FirstOrDefault();
        return best == null ? null : new ClaudeFiles(best.DirectoryName!);
    }

    /// <summary>
    /// 이 프로그램이 모르는 로그인 항목이 있으면 전환을 그만둔다. 아는 항목만 바꾸면 Claude 가 두 계정에 반씩 걸친다.
    /// Claude 가 마지막에 저장해 둔 저널도 다음 시작 때 config.json 에 들어가므로 함께 본다.
    /// </summary>
    public void CheckSignInKeys()
    {
        var names = new List<string>();
        if (File.Exists(ConfigPath))
            names.AddRange(JsonEntries.Parse(File.ReadAllBytes(ConfigPath)).Names);
        names.AddRange(ClaudeJournal.Keys(this));

        var unknown = names
            .Where(n => n.StartsWith(TokenCachePrefix, StringComparison.Ordinal) && !AuthKeys.Contains(n))
            .Distinct()
            .ToList();
        if (unknown.Count > 0)
        {
            throw new ClaudeAbortException(
                $"Claude 가 이 프로그램이 모르는 방식({string.Join(", ", unknown)})으로 로그인을 보관하고 있어 전환을 그만뒀습니다.\n"
                + "아무것도 바꾸지 않았습니다. 프로그램을 새 버전으로 바꿔 주세요.");
        }
    }

    private static IEnumerable<string> SubDirs(string parent, string pattern) =>
        Directory.Exists(parent) ? Directory.GetDirectories(parent, pattern) : [];
}

/// <summary>
/// 맨 위 항목의 순서와 값의 원래 글자를 그대로 지키는 JSON 객체.
/// config.json 에서 손댄 항목만 달라지게 한다.
/// </summary>
internal sealed class JsonEntries
{
    private static readonly byte[] Bom = [0xEF, 0xBB, 0xBF];
    private static readonly JsonSerializerOptions NameOptions = new() { Encoder = JavaScriptEncoder.UnsafeRelaxedJsonEscaping };

    private readonly List<(string Name, string Raw)> _items = [];

    public IEnumerable<string> Names => _items.Select(i => i.Name);

    /// <summary>항목 앞의 들여쓰기. null 이면 줄을 나누지 않고 붙여 적는다.</summary>
    public string? Indent { get; private set; } = "\t";

    /// <summary>JSON 객체가 아니면 JsonException. keepStyle 이면 읽은 파일의 들여쓰기대로 다시 적는다.</summary>
    public static JsonEntries Parse(ReadOnlySpan<byte> bytes, bool keepStyle = false)
    {
        // Claude 는 맨 앞의 BOM 을 건너뛰고 읽는다
        if (bytes.StartsWith(Bom))
            bytes = bytes[Bom.Length..];

        using var doc = JsonDocument.Parse(bytes.ToArray());
        if (doc.RootElement.ValueKind != JsonValueKind.Object)
            throw new JsonException("JSON 객체가 아닙니다.");

        var entries = new JsonEntries();
        foreach (var property in doc.RootElement.EnumerateObject())
            entries.Set(property.Name, property.Value.GetRawText());
        if (keepStyle)
            entries.Indent = DetectIndent(bytes);
        return entries;
    }

    // 여는 괄호와 첫 항목 사이에 줄바꿈이 있으면 그 뒤의 공백이 들여쓰기다
    private static string? DetectIndent(ReadOnlySpan<byte> bytes)
    {
        var rest = bytes[(bytes.IndexOf((byte)'{') + 1)..];
        var end = rest.IndexOfAnyExcept(" \t\r\n"u8);
        var gap = Encoding.UTF8.GetString(end < 0 ? rest : rest[..end]);
        var line = gap.LastIndexOf('\n');
        return line < 0 ? null : gap[(line + 1)..];
    }

    public bool Has(string name) => _items.Any(i => i.Name == name);

    public string? GetRaw(string name)
    {
        var index = _items.FindIndex(i => i.Name == name);
        return index < 0 ? null : _items[index].Raw;
    }

    /// <summary>값이 문자열이 아니거나 항목이 없으면 null.</summary>
    public string? GetString(string name)
    {
        if (GetRaw(name) is not { } raw)
            return null;
        using var doc = JsonDocument.Parse(raw);
        return doc.RootElement.ValueKind == JsonValueKind.String ? doc.RootElement.GetString() : null;
    }

    public void Set(string name, string raw)
    {
        var index = _items.FindIndex(i => i.Name == name);
        if (index < 0)
            _items.Add((name, raw));
        else
            _items[index] = (name, raw);
    }

    public void Remove(string name) => _items.RemoveAll(i => i.Name == name);

    /// <summary>Claude 가 쓰는 모양대로 적는다. 기본은 탭 들여쓰기이고 끝 줄바꿈이 없다.</summary>
    public byte[] ToBytes()
    {
        if (_items.Count == 0)
            return "{}"u8.ToArray();
        if (Indent == null)
            return Encoding.UTF8.GetBytes("{" + string.Join(",", _items.Select(i => $"{JsonSerializer.Serialize(i.Name, NameOptions)}:{i.Raw}")) + "}");

        var lines = _items.Select(i => $"{Indent}{JsonSerializer.Serialize(i.Name, NameOptions)}: {i.Raw}");
        return Encoding.UTF8.GetBytes("{\n" + string.Join(",\n", lines) + "\n}");
    }
}

/// <summary>
/// Claude 가 로그인 토큰을 잠근 방식을 푼다. 열쇠는 Local State 에 있고 Windows 사용자 계정으로 잠겨 있다.
/// 값은 "v10" + 12바이트 nonce + 암호문 + 16바이트 꼬리표(AES-256-GCM)다.
/// </summary>
internal static class ClaudeCrypto
{
    public const string KeyHeader = "DPAPI";
    public const string ValueHeader = "v10";
    public const int NonceSize = 12;
    public const int TagSize = 16;

    // 프로필과 사용량을 읽을 수 있는 토큰만 고른다
    private const string ProfileScope = "user:profile";

    public static byte[] LoadKey(string localStatePath)
    {
        using var doc = JsonDocument.Parse(File.ReadAllBytes(localStatePath));
        var encoded = doc.RootElement.GetProperty("os_crypt").GetProperty("encrypted_key").GetString() ?? "";
        var blob = Convert.FromBase64String(encoded);
        var header = Encoding.ASCII.GetBytes(KeyHeader);
        if (blob.Length <= header.Length || !blob.AsSpan().StartsWith(header))
            throw new CryptographicException("Local State 의 열쇠가 알던 모양이 아닙니다.");
        return ProtectedData.Unprotect(blob[header.Length..], null, DataProtectionScope.CurrentUser);
    }

    public static byte[] Decrypt(byte[] key, string base64Value)
    {
        var data = Convert.FromBase64String(base64Value);
        var header = Encoding.ASCII.GetBytes(ValueHeader);
        if (data.Length < header.Length + NonceSize + TagSize || !data.AsSpan().StartsWith(header))
            throw new CryptographicException("잠긴 값이 알던 모양이 아닙니다.");

        var nonce = data.AsSpan(header.Length, NonceSize);
        var cipher = data.AsSpan(header.Length + NonceSize, data.Length - header.Length - NonceSize - TagSize);
        var tag = data.AsSpan(data.Length - TagSize);
        var plain = new byte[cipher.Length];
        using var aes = new AesGcm(key, TagSize);
        aes.Decrypt(nonce, cipher, tag, plain);
        return plain;
    }

    /// <summary>
    /// 풀어 낸 토큰 묶음에서 그 계정의 가장 새 토큰을 고른다. 없으면 null.
    /// 항목 이름은 "acct:계정|클라이언트:조직:대상:권한" 모양이다.
    /// </summary>
    public static BearerToken? PickToken(byte[] plainJson, string accountUuid)
    {
        using var doc = JsonDocument.Parse(plainJson);
        if (doc.RootElement.ValueKind != JsonValueKind.Object)
            return null;

        string? best = null;
        long bestExpiry = 0;
        foreach (var entry in doc.RootElement.EnumerateObject())
        {
            if (!entry.Name.StartsWith($"acct:{accountUuid}|", StringComparison.Ordinal)
                || !entry.Name.Contains(ProfileScope, StringComparison.Ordinal)
                || entry.Value.ValueKind != JsonValueKind.Object)
                continue;

            var token = entry.Value.TryGetProperty("token", out var t) && t.ValueKind == JsonValueKind.String ? t.GetString() : null;
            var expiry = entry.Value.TryGetProperty("expiresAt", out var e) && e.TryGetDouble(out var ms) ? (long)ms : 0;
            if (!string.IsNullOrEmpty(token) && expiry > bestExpiry)
                (best, bestExpiry) = (token, expiry);
        }

        return best == null ? null : new BearerToken(best, null, DateTimeOffset.FromUnixTimeMilliseconds(bestExpiry));
    }
}

/// <summary>
/// Claude 는 설정을 config.json.journal 에 먼저 적고 config.json 에 옮긴다.
/// 저널 첫 줄은 "자료의 SHA-256, 덮어쓸 config.json 의 SHA-256, ..." 이고 그 뒤가 자료다.
/// 옮기기 전에 꺼진 Claude 는 다음 시작 때, config.json 이 그때 그 파일일 때에만 저널을 반영한다.
/// </summary>
internal static class ClaudeJournal
{
    private const int DigestLength = 64;
    private const string NoFile = "-";
    private const string NoDigest = ".";

    private const string SettingsChanged =
        "전환하는 사이에 Claude 가 다시 켜졌거나 설정을 저장해서 전환을 그만뒀습니다.\nClaude 가 켜진 뒤 다시 시도해 주세요.";

    private const string UnknownJournal =
        "Claude 의 설정 저널(config.json.journal)이 이 프로그램이 아는 모양이 아니라 전환을 그만뒀습니다.\n"
        + "아무것도 바꾸지 않았습니다. Claude 를 한 번 켰다가 다시 시도해 주세요.";

    public static ClaudeAbortException ChangedError() => new(SettingsChanged);

    /// <summary>
    /// 남은 저널을 Claude 가 다음 시작 때 할 대로 처리한다. 전환이 config.json 을 고치기 전에 부른다.
    /// 맞는 저널은 config.json 에 반영하고, 나머지는 지운다. 반영했으면 applied 가 true 다.
    /// closed 는 Claude 가 아직 꺼져 있는지 답한다.
    /// </summary>
    public static void Settle(ClaudeFiles files, Func<bool> closed, out bool applied)
    {
        applied = false;

        // #01. 저널과 config.json 을 읽는다
        if (ReadOrNull(files.JournalPath) is not { } journal)
            return;
        var config = ReadOrNull(files.ConfigPath);

        // #02. 첫 줄이 온전한데 모르는 모양이면 손대지 않는다. 지우면 Claude 의 마지막 저장을 잃는다.
        var torn = !journal.Contains((byte)'\n');
        if (!torn && !IsKnown(journal))
            throw new ClaudeAbortException(UnknownJournal);

        // #03. 읽은 뒤로 Claude 가 켜졌거나 파일이 달라졌으면 그만둔다
        bool AsRead() => closed() && Same(files.JournalPath, journal) && Same(files.ConfigPath, config);
        var data = Fits(journal, config);
        if (!AsRead())
            throw new ClaudeAbortException(SettingsChanged);

        // #04. 맞는 저널은 반영하고, 저널을 지운다
        if (data != null)
        {
            AccountStore.WriteAtomic(files.ConfigPath, data);
            applied = true;
            config = data;
            if (!AsRead())
                throw new ClaudeAbortException(SettingsChanged);
        }

        File.Delete(files.JournalPath);
    }

    /// <summary>저널이 담은 설정의 항목 이름. 저널이 없거나 자료를 읽을 수 없으면 비어 있다.</summary>
    public static IReadOnlyList<string> Keys(ClaudeFiles files)
    {
        if (ReadOrNull(files.JournalPath) is not { } journal)
            return [];

        var newline = Array.IndexOf(journal, (byte)'\n');
        if (newline < 0)
            return [];

        try
        {
            return JsonEntries.Parse(journal.AsSpan(newline + 1)).Names.ToList();
        }
        catch (JsonException)
        {
            return [];
        }
    }

    // 첫 줄이 "자료 해시 + 덮어쓴 파일 해시 하나 이상" 인지
    internal static bool IsKnown(byte[] journal)
    {
        var newline = Array.IndexOf(journal, (byte)'\n');
        if (newline < 0)
            return false;

        var fields = Encoding.UTF8.GetString(journal, 0, newline).Split(' ');
        return fields.Length >= 2
               && IsDigest(fields[0])
               && fields.Skip(1).All(f => f == NoFile || f == NoDigest || IsDigest(f));
    }

    // 반영할 자료를 돌려준다. 온전하고, 지금 config.json 위에 쓰인 것이고, JSON 일 때만이다.
    internal static byte[]? Fits(byte[] journal, byte[]? config)
    {
        var newline = Array.IndexOf(journal, (byte)'\n');
        if (newline < 0)
            return null;

        var head = Encoding.UTF8.GetString(journal, 0, newline).Split(' ');
        var data = journal[(newline + 1)..];
        if (head.Length < 2 || head[0] != Digest(data) || !IsJson(data))
            return null;

        var current = config == null ? NoFile : Digest(config);
        return head.Skip(1).Contains(current) ? data : null;
    }

    internal static string Digest(byte[] bytes) => Convert.ToHexStringLower(SHA256.HashData(bytes));

    private static bool IsDigest(string text) => text.Length == DigestLength && text.All(Uri.IsHexDigit);

    private static bool IsJson(byte[] data)
    {
        try
        {
            JsonEntries.Parse(data);
            return true;
        }
        catch (JsonException)
        {
            return false;
        }
    }

    private static bool Same(string path, byte[]? expected)
    {
        var now = ReadOrNull(path);
        return expected == null ? now == null : now != null && now.AsSpan().SequenceEqual(expected);
    }

    private static byte[]? ReadOrNull(string path)
    {
        try
        {
            return File.ReadAllBytes(path);
        }
        catch (Exception ex) when (ex is FileNotFoundException or DirectoryNotFoundException)
        {
            return null;
        }
    }
}
