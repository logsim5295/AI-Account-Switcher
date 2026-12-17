using System.Globalization;
using System.Net;
using System.Net.Http.Headers;
using System.Security.Cryptography;
using System.Text.Json;

namespace AIAccountSwitcher;

internal enum UsageState { Ok, Expired, Failed }

/// <summary>사용량 창 하나. 5시간 창이나 주간 창이다. Name 은 모델 하나에만 걸린 한도의 모델 이름이다.</summary>
internal sealed record UsageWindow(double UsedPercent, long WindowSeconds, DateTimeOffset? ResetAt, string? Name = null);

/// <summary>Extra 는 모델별 한도다. 없으면 null 이다.</summary>
internal sealed record UsageSnapshot(
    UsageState State, UsageWindow? Primary, UsageWindow? Secondary, DateTimeOffset At, IReadOnlyList<UsageWindow>? Extra = null);

/// <summary>패널에 그리는 사용량 막대 하나. Reset 은 초기화 시각이고, 지났거나 모르면 null 이다.</summary>
internal readonly record struct UsageBar(string Label, int Percent, string? Reset);

/// <summary>응답 하나에서 읽은 창들.</summary>
internal readonly record struct UsageWindows(UsageWindow? Primary, UsageWindow? Secondary, IReadOnlyList<UsageWindow>? Extra = null);

/// <summary>조회 응답. Status 0 은 서버에 닿지 못했다는 뜻이다.</summary>
internal readonly record struct UsageResponse(int Status, byte[]? Body, TimeSpan? RetryAfter);

/// <summary>
/// 사용량을 묻는 서비스 하나. Stamp 는 그 계정의 로그인이 바뀌면 달라지는 값이다.
/// Stamp 와 Bearer 는 예외를 던지지 않는다.
/// </summary>
internal sealed record UsageSource(
    Func<IReadOnlyList<Account>> Accounts,
    Func<Account, string> Stamp,
    Func<Account, BearerToken?> Bearer,
    Func<BearerToken, Task<UsageResponse>> Fetch,
    Func<byte[], DateTimeOffset, UsageWindows?> Parse);

/// <summary>사용량 응답을 해석하고 화면 글로 바꾼다.</summary>
internal static class UsageFormat
{
    private const long FiveHours = 5 * 3600;
    private const long OneDay = 24 * 3600;
    private const long OneWeek = 7 * OneDay;

    // 이보다 큰 초 값은 밀리초를 잘못 보낸 것으로 보고 버린다
    private const double MaxResetSeconds = 1e11;

    /// <summary>응답 모양이 아니면 null. 창이 하나도 없는 응답은 둘 다 null 인 결과다.</summary>
    public static UsageWindows? Parse(byte[] json, DateTimeOffset now)
    {
        try
        {
            using var doc = JsonDocument.Parse(json);
            var root = doc.RootElement;
            if (root.ValueKind != JsonValueKind.Object)
                return null;
            if (!root.TryGetProperty("rate_limit", out var limit) || limit.ValueKind != JsonValueKind.Object)
                return new UsageWindows(null, null);

            return new UsageWindows(ReadWindow(limit, "primary_window", now), ReadWindow(limit, "secondary_window", now));
        }
        catch (JsonException)
        {
            return null;
        }
    }

    /// <summary>Claude 의 응답. 계정에 없는 한도는 항목이 없거나 값이 null 이다.</summary>
    public static UsageWindows? ParseClaude(byte[] json, DateTimeOffset now)
    {
        try
        {
            using var doc = JsonDocument.Parse(json);
            var root = doc.RootElement;
            return root.ValueKind == JsonValueKind.Object
                ? new UsageWindows(
                    ReadClaudeWindow(root, "five_hour", FiveHours),
                    ReadClaudeWindow(root, "seven_day", OneWeek),
                    ReadClaudeModelLimits(root))
                : null;
        }
        catch (JsonException)
        {
            return null;
        }
    }

    /// <summary>창의 길이를 부르는 이름.</summary>
    public static string Label(long windowSeconds) => windowSeconds switch
    {
        <= 0 => "한도",
        FiveHours => "5시간",
        OneWeek => "주간",
        < 2 * OneDay => $"{Math.Max(1, (int)Math.Round(windowSeconds / 3600.0))}시간",
        _ => $"{(int)Math.Round(windowSeconds / (double)OneDay)}일",
    };

    /// <summary>초기화 시각이 지난 창은 다시 0% 에서 시작한다.</summary>
    public static int Percent(UsageWindow window, DateTimeOffset now) =>
        window.ResetAt <= now ? 0 : (int)Math.Round(Math.Clamp(window.UsedPercent, 0, 100));

    /// <summary>메뉴의 계정 둘째 줄에 적는 글. 보여 줄 것이 없으면 null. withReset 이 false 면 초기화 시각을 뺀다.</summary>
    public static string? Describe(UsageSnapshot? snapshot, DateTimeOffset now, bool withReset = true)
    {
        if (snapshot == null)
            return null;
        if (snapshot.State == UsageState.Expired)
            return "사용량: 로그인 갱신 필요 (전환하면 갱신됩니다)";
        if (snapshot.State == UsageState.Failed)
            return "사용량: 조회 실패";

        var parts = new[] { snapshot.Primary, snapshot.Secondary }
            .Where(w => w != null)
            .Select(w => Describe(w!, now, withReset))
            .ToList();

        // 모델별 한도의 초기화 시각이 주간 창과 같으면 되풀이해 적지 않는다
        foreach (var extra in snapshot.Extra ?? [])
            parts.Add(Describe(extra, now, withReset && extra.ResetAt != snapshot.Secondary?.ResetAt));
        return parts.Count == 0 ? "사용량: 정보 없음" : string.Join("  ·  ", parts);
    }

    /// <summary>패널의 계정 카드에 그리는 막대들. 막대가 없으면 Note 에 까닭을 적는다. 조회한 적이 없으면 둘 다 비어 있다.</summary>
    /// <summary>retryAt 은 서버가 요청이 많다고 해서 다시 묻기로 한 시각이다.</summary>
    public static (IReadOnlyList<UsageBar> Bars, string? Note) Bars(UsageSnapshot? snapshot, DateTimeOffset now, DateTimeOffset? retryAt = null)
    {
        // 보일 값 없이 기다리는 동안은 언제 다시 묻는지 알린다
        if (snapshot is not { State: UsageState.Ok } && retryAt is { } retry && retry > now)
            return ([], $"요청이 많아 {retry.ToLocalTime().ToString("HH:mm", CultureInfo.InvariantCulture)} 에 다시 조회합니다");
        if (snapshot == null)
            return ([], null);
        if (snapshot.State == UsageState.Expired)
            return ([], "로그인 갱신 필요 (전환하면 갱신됩니다)");
        if (snapshot.State == UsageState.Failed)
            return ([], "사용량 조회 실패");

        var bars = new[] { snapshot.Primary, snapshot.Secondary }
            .Concat(snapshot.Extra ?? [])
            .Where(w => w != null)
            .Select(w => new UsageBar(WindowLabel(w!), Percent(w!, now), ResetText(w!, now)))
            .ToList();
        return bars.Count == 0 ? ([], "사용량 정보 없음") : (bars, null);
    }

    private static string Describe(UsageWindow window, DateTimeOffset now, bool withReset)
    {
        var text = $"{WindowLabel(window)} {Percent(window, now)}%";
        return withReset && ResetText(window, now) is { } when ? $"{text} ({when} 초기화)" : text;
    }

    private static string WindowLabel(UsageWindow window) =>
        window.Name == null ? Label(window.WindowSeconds) : $"{window.Name} {Label(window.WindowSeconds)}";

    // 오늘이면 시각만, 아니면 날짜까지 적는다. Windows 의 날짜 구분 글자 설정과 상관없이 같은 모양이다.
    private static string? ResetText(UsageWindow window, DateTimeOffset now)
    {
        if (window.ResetAt is not { } reset || reset <= now)
            return null;

        var local = reset.ToLocalTime();
        var format = local.Date == now.ToLocalTime().Date ? "HH:mm" : "M/d HH:mm";
        return local.ToString(format, CultureInfo.InvariantCulture);
    }

    private static UsageWindow? ReadWindow(JsonElement limit, string name, DateTimeOffset now)
    {
        if (!limit.TryGetProperty(name, out var w) || w.ValueKind != JsonValueKind.Object)
            return null;

        var used = ReadNumber(w, "used_percent") ?? 0;
        var seconds = (long)(ReadNumber(w, "limit_window_seconds") ?? 0);

        // 초기화 시각은 절대 시각이 우선이고, 없으면 남은 초로 계산한다
        DateTimeOffset? reset = null;
        if (ReadNumber(w, "reset_at") is { } at and > 0)
            reset = DateTimeOffset.FromUnixTimeSeconds((long)at);
        else if (ReadNumber(w, "reset_after_seconds") is { } after and > 0)
            reset = now.AddSeconds(after);

        return new UsageWindow(used, seconds, reset);
    }

    private static UsageWindow? ReadClaudeWindow(JsonElement root, string name, long seconds)
    {
        if (!root.TryGetProperty(name, out var w) || w.ValueKind != JsonValueKind.Object
            || ReadNumber(w, "utilization") is not { } used)
            return null;

        return new UsageWindow(used, seconds, ReadClaudeReset(w));
    }

    // limits 목록에서 모델 하나에만 걸린 한도(scope.model.display_name 이 있는 것)를 고른다. Fable 주간 한도가 여기에 온다.
    private static List<UsageWindow>? ReadClaudeModelLimits(JsonElement root)
    {
        if (!root.TryGetProperty("limits", out var limits) || limits.ValueKind != JsonValueKind.Array)
            return null;

        var found = new List<UsageWindow>();
        foreach (var limit in limits.EnumerateArray())
        {
            if (limit.ValueKind != JsonValueKind.Object
                || !limit.TryGetProperty("scope", out var scope) || scope.ValueKind != JsonValueKind.Object
                || !scope.TryGetProperty("model", out var model) || model.ValueKind != JsonValueKind.Object
                || !model.TryGetProperty("display_name", out var name) || name.ValueKind != JsonValueKind.String
                || string.IsNullOrWhiteSpace(name.GetString())
                || (ReadNumber(limit, "percent_precise") ?? ReadNumber(limit, "percent")) is not { } used)
                continue;

            var group = limit.TryGetProperty("group", out var g) && g.ValueKind == JsonValueKind.String ? g.GetString() : null;
            var seconds = group switch { "weekly" => OneWeek, "session" => FiveHours, _ => 0 };
            found.Add(new UsageWindow(used, seconds, ReadClaudeReset(limit), name.GetString()!.Trim()));
        }

        return found.Count == 0 ? null : found;
    }

    // 초기화 시각은 날짜 글이거나 1970년부터 센 초다
    private static DateTimeOffset? ReadClaudeReset(JsonElement w)
    {
        if (!w.TryGetProperty("resets_at", out var at))
            return null;
        if (at.ValueKind == JsonValueKind.String
            && DateTimeOffset.TryParse(at.GetString(), CultureInfo.InvariantCulture, DateTimeStyles.RoundtripKind, out var parsed))
            return parsed;
        if (at.ValueKind == JsonValueKind.Number && at.TryGetDouble(out var secs) && secs is > 0 and < MaxResetSeconds)
            return DateTimeOffset.FromUnixTimeMilliseconds((long)(secs * 1000));
        return null;
    }

    private static double? ReadNumber(JsonElement obj, string name) =>
        obj.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.Number && value.TryGetDouble(out var number)
            ? number
            : null;
}

/// <summary>Codex · Claude 앱이 쓰는 것과 같은 주소에 사용량을 묻는다. 토큰은 그 서비스의 주소 밖으로 나가지 않는다.</summary>
internal static class UsageHttp
{
    private const string CodexUrl = "https://chatgpt.com/backend-api/wham/usage";
    private const string CodexAccountHeader = "chatgpt-account-id";

    private const string ClaudeUsageUrl = "https://api.anthropic.com/api/oauth/usage";
    private const string ClaudeProfileUrl = "https://api.anthropic.com/api/oauth/profile";
    private const string ClaudeBetaHeader = "anthropic-beta";
    private const string ClaudeBeta = "oauth-2025-04-20";

    // 다른 주소로 넘기는 응답을 따라가지 않는다. 토큰이 다른 곳에 실리지 않게 한다.
    private static readonly HttpClient Client = new(new SocketsHttpHandler { AllowAutoRedirect = false })
    {
        Timeout = TimeSpan.FromSeconds(15),
    };

    /// <summary>Codex 계정 보관함을 사용량 조회에 잇는다.</summary>
    public static UsageSource CodexSource(AccountStore store, Func<BearerToken, Task<UsageResponse>> fetch) => new(
        () => store.Accounts,
        account => account.SavedAt.UtcTicks.ToString(CultureInfo.InvariantCulture),
        account =>
        {
            try
            {
                return store.LoadAuth(account.Id) is { } auth ? AuthFile.ReadBearer(auth) : null;
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or CryptographicException)
            {
                return null;
            }
        },
        fetch,
        UsageFormat.Parse);

    public static Task<UsageResponse> FetchCodexAsync(BearerToken bearer) =>
        GetAsync(CodexUrl, bearer, string.IsNullOrEmpty(bearer.AccountId) ? null : (CodexAccountHeader, bearer.AccountId));

    public static Task<UsageResponse> FetchClaudeAsync(BearerToken bearer) =>
        GetAsync(ClaudeUsageUrl, bearer, (ClaudeBetaHeader, ClaudeBeta));

    /// <summary>토큰이 누구 것인지(이메일 · 요금제) 묻는다.</summary>
    public static Task<UsageResponse> FetchClaudeProfileAsync(BearerToken bearer) =>
        GetAsync(ClaudeProfileUrl, bearer, (ClaudeBetaHeader, ClaudeBeta));

    private static async Task<UsageResponse> GetAsync(string url, BearerToken bearer, (string Name, string Value)? header)
    {
        try
        {
            using var request = new HttpRequestMessage(HttpMethod.Get, url);
            request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", bearer.Token);
            request.Headers.UserAgent.ParseAdd("AIAccountSwitcher/1.0");
            if (header is { } extra)
                request.Headers.TryAddWithoutValidation(extra.Name, extra.Value);

            using var response = await Client.SendAsync(request);
            var body = await response.Content.ReadAsByteArrayAsync();
            return new UsageResponse((int)response.StatusCode, body, response.Headers.RetryAfter?.Delta);
        }
        catch (Exception ex) when (ex is HttpRequestException or TaskCanceledException)
        {
            return new UsageResponse(0, null, null);
        }
    }
}

/// <summary>
/// 마지막으로 읽은 사용량을 파일에 둔다. 프로그램을 다시 띄운 직후에 보일 값이다.
/// 퍼센트와 시각만 담고 토큰은 담지 않는다. 화면 스레드에서만 부른다.
/// </summary>
internal sealed class UsageCache
{
    private readonly string _path;
    private readonly Dictionary<string, UsageSnapshot> _items;
    private bool _dirty;

    public UsageCache(string path)
    {
        _path = path;
        _items = Load(path);
    }

    public UsageSnapshot? Get(string key) => _items.GetValueOrDefault(key);

    public void Set(string key, UsageSnapshot snapshot)
    {
        if (_items.GetValueOrDefault(key) == snapshot)
            return;

        _items[key] = snapshot;
        _dirty = true;
    }

    public void Remove(string key) => _dirty |= _items.Remove(key);

    /// <summary>바뀐 것이 있을 때만 쓴다. 쓰지 못해도 조회는 이어 간다.</summary>
    public void Flush()
    {
        if (!_dirty)
            return;

        try
        {
            AccountStore.WriteAtomic(_path, JsonSerializer.SerializeToUtf8Bytes(_items));
            _dirty = false;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            AppLog.Write($"[사용량] 보관 실패 {ex.Message}");
        }
    }

    // 파일이 없거나 깨졌으면 빈 채로 시작한다
    private static Dictionary<string, UsageSnapshot> Load(string path)
    {
        try
        {
            if (!File.Exists(path))
                return [];

            var items = JsonSerializer.Deserialize<Dictionary<string, UsageSnapshot?>>(File.ReadAllBytes(path)) ?? [];
            return items.Where(p => p.Value is { State: UsageState.Ok }).ToDictionary(p => p.Key, p => p.Value!);
        }
        catch (Exception ex) when (ex is JsonException or IOException or UnauthorizedAccessException or NotSupportedException)
        {
            return [];
        }
    }
}

/// <summary>
/// 계정마다 사용량을 주기적으로 받아 둔다. 화면 스레드에서만 부른다.
/// 안 쓰는 계정의 토큰은 갱신하지 않는다. 갱신하면 보관한 로그인과 어긋날 수 있다.
/// </summary>
internal sealed class UsageMonitor
{
    public static readonly TimeSpan ActiveInterval = TimeSpan.FromMinutes(2);
    public static readonly TimeSpan IdleInterval = TimeSpan.FromMinutes(10);

    // 서버가 너무 잦다고 할 때 쉬는 시간. 거듭되면 두 배씩 늘린다.
    public static readonly TimeSpan FirstBackoff = TimeSpan.FromMinutes(5);
    public static readonly TimeSpan MaxBackoff = TimeSpan.FromMinutes(30);

    private sealed class Entry
    {
        public UsageSnapshot? Snapshot;
        public DateTimeOffset? LastAttempt;
        public TimeSpan? Backoff;

        // 이 로그인으로는 더 물어도 소용없다는 표시. 로그인이 바뀌면 다시 묻는다.
        public string? GaveUpStamp;
    }

    private readonly UsageSource _source;
    private readonly Func<DateTimeOffset> _now;
    private readonly Dictionary<string, Entry> _entries = [];
    private readonly UsageCache? _cache;
    private readonly string _scope;
    private bool _running;

    /// <summary>cache 를 주면 읽은 값을 거기에 두고, 처음 묻기 전에는 거기 있던 값을 보인다. scope 는 서비스를 가르는 이름이다.</summary>
    public UsageMonitor(UsageSource source, Func<DateTimeOffset>? now = null, UsageCache? cache = null, string scope = "")
    {
        _source = source;
        _now = now ?? (() => DateTimeOffset.Now);
        _cache = cache;
        _scope = scope;
    }

    public UsageSnapshot? Get(string accountId) =>
        _entries.TryGetValue(accountId, out var entry) ? entry.Snapshot : _cache?.Get(Key(accountId));

    /// <summary>서버가 요청이 많다고 해서 쉬는 중이면 다시 묻는 시각, 아니면 null.</summary>
    public DateTimeOffset? RetryAt(string accountId) =>
        _entries.GetValueOrDefault(accountId) is { Backoff: { } wait, LastAttempt: { } last } ? last + wait : null;

    private string Key(string accountId) => $"{_scope}:{accountId}";

    /// <summary>조회할 때가 된 계정만 묻는다. 화면에 보일 값이 바뀌었으면 true.</summary>
    public async Task<bool> RefreshAsync(string? activeId, bool force)
    {
        if (_running)
            return false;

        _running = true;
        try
        {
            var changed = false;
            var accounts = _source.Accounts().ToList();
            foreach (var account in accounts)
            {
                if (!_entries.TryGetValue(account.Id, out var entry))
                    _entries[account.Id] = entry = new Entry { Snapshot = _cache?.Get(Key(account.Id)) };
                if (!IsDue(account, entry, account.Id == activeId, force))
                    continue;

                changed |= await FetchAsync(account, entry);
                if (entry.Snapshot is { State: UsageState.Ok } read)
                    _cache?.Set(Key(account.Id), read);
                else
                    _cache?.Remove(Key(account.Id));
            }

            // 지운 계정의 값은 버린다
            foreach (var id in _entries.Keys.Where(id => accounts.All(a => a.Id != id)).ToList())
            {
                _entries.Remove(id);
                _cache?.Remove(Key(id));
            }

            _cache?.Flush();
            return changed;
        }
        finally
        {
            _running = false;
        }
    }

    private bool IsDue(Account account, Entry entry, bool isActive, bool force)
    {
        // 포기한 계정은 로그인이 바뀐 때에만, 그리고 바뀐 즉시 다시 묻는다
        if (entry.GaveUpStamp is { } gaveUpStamp)
        {
            if (gaveUpStamp == _source.Stamp(account))
                return false;
            entry.GaveUpStamp = null;
            return true;
        }

        if (entry.LastAttempt is not { } last)
            return true;

        // 서버가 쉬라고 한 동안은 직접 새로 고쳐도 묻지 않는다
        var elapsed = _now() - last;
        if (entry.Backoff is { } backoff)
            return elapsed >= backoff;
        return force || elapsed >= (isActive ? ActiveInterval : IdleInterval);
    }

    private async Task<bool> FetchAsync(Account account, Entry entry)
    {
        var now = _now();
        var before = entry.Snapshot;
        entry.LastAttempt = now;

        // #01. 보관한 로그인에서 토큰을 꺼낸다. API 키 계정은 사용량이 없다.
        var bearer = _source.Bearer(account);
        if (bearer == null)
        {
            entry.GaveUpStamp = _source.Stamp(account);
            entry.Snapshot = null;
            return before != null;
        }

        // #02. 기한이 지난 토큰은 보내지 않는다
        if (bearer.ExpiresAt <= now)
            return GiveUp(account, entry, now);

        // #03. 조회한다
        var response = await _source.Fetch(bearer);
        switch (response.Status)
        {
            case (int)HttpStatusCode.OK when response.Body != null && _source.Parse(response.Body, now) is { } windows:
                entry.Backoff = null;
                entry.Snapshot = new UsageSnapshot(UsageState.Ok, windows.Primary, windows.Secondary, now, windows.Extra);
                break;

            case (int)HttpStatusCode.Unauthorized:
                return GiveUp(account, entry, now);

            case (int)HttpStatusCode.TooManyRequests:
                // 서버가 알려 준 시간이 더 길 때만 그것을 따른다. 0초를 알려 주는 서버가 있어 그대로 믿으면 쉬지 않고 묻게 된다.
                var next = entry.Backoff is { } current ? current * 2 : FirstBackoff;
                var wait = next < MaxBackoff ? next : MaxBackoff;
                entry.Backoff = response.RetryAfter is { } asked && asked > wait ? asked : wait;
                AppLog.Write($"[사용량] 조회 쉼 계정={account.Name} 이유=429 쉬는시간={entry.Backoff}");

                // 보일 값이 없으면 카드의 안내가 바뀌므로 화면을 다시 그리게 한다
                return entry.Snapshot is not { State: UsageState.Ok };

            default:
                // 받아 둔 값이 있으면 그대로 보여 주고, 없을 때만 실패로 적는다
                entry.Backoff = null;
                if (entry.Snapshot is not { State: UsageState.Ok })
                    entry.Snapshot = new UsageSnapshot(UsageState.Failed, null, null, now);
                break;
        }

        if (before?.State != entry.Snapshot?.State)
            AppLog.Write($"[사용량] 상태 계정={account.Name} 상태={entry.Snapshot?.State} 응답={response.Status} 값={UsageFormat.Describe(entry.Snapshot, now)}");
        return before != entry.Snapshot;
    }

    private bool GiveUp(Account account, Entry entry, DateTimeOffset now)
    {
        var wasExpired = entry.Snapshot?.State == UsageState.Expired;
        entry.GaveUpStamp = _source.Stamp(account);
        entry.Backoff = null;
        entry.Snapshot = new UsageSnapshot(UsageState.Expired, null, null, now);
        if (!wasExpired)
            AppLog.Write($"[사용량] 상태 계정={account.Name} 상태=Expired 이유=로그인 기한 지남");
        return !wasExpired;
    }
}
