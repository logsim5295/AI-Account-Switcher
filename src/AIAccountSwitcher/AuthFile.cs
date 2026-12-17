using System.Buffers.Text;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;

namespace AIAccountSwitcher;

/// <summary>auth.json 에서 읽어 낸 계정 식별 정보. 토큰 값은 담지 않는다.</summary>
internal sealed record AuthInfo(string Identity, string Label, string? Email, string? Plan);

/// <summary>사용량 조회에 싣는 토큰. 로그와 화면에 내보내지 않는다.</summary>
internal sealed record BearerToken(string Token, string? AccountId, DateTimeOffset? ExpiresAt);

/// <summary>Codex 의 auth.json 을 읽어 어느 계정의 로그인인지 가려낸다.</summary>
internal static class AuthFile
{
    // id_token 안에서 ChatGPT 계정 정보를 담는 claim 이름
    private const string AuthClaim = "https://api.openai.com/auth";

    // API 키 계정을 구분하는 해시 길이(16진수 글자 수)
    private const int KeyHashLength = 16;

    // 화면에 보여 주는 API 키 끝자리 수
    private const int KeyTailLength = 4;

    /// <summary>계정을 알아낼 수 없으면 null 을 돌려준다.</summary>
    public static AuthInfo? Parse(byte[] json)
    {
        try
        {
            using var doc = JsonDocument.Parse(json);
            var root = doc.RootElement;
            if (root.ValueKind != JsonValueKind.Object)
                return null;

            // #01. ChatGPT 로그인
            if (root.TryGetProperty("tokens", out var tokens) && tokens.ValueKind == JsonValueKind.Object)
            {
                var info = FromTokens(tokens);
                if (info != null)
                    return info;
            }

            // #02. API 키 로그인
            var key = GetString(root, "OPENAI_API_KEY");
            if (string.IsNullOrWhiteSpace(key))
                return null;

            var hash = Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(key)))[..KeyHashLength];
            var tail = key.Length > KeyTailLength ? key[^KeyTailLength..] : key;
            return new AuthInfo($"apikey:{hash}", $"API 키 …{tail}", null, "api key");
        }
        catch (JsonException)
        {
            return null;
        }
    }

    /// <summary>사용량 조회에 쓸 access token 을 꺼낸다. API 키 로그인이면 null.</summary>
    public static BearerToken? ReadBearer(byte[] json)
    {
        try
        {
            using var doc = JsonDocument.Parse(json);
            var root = doc.RootElement;
            if (root.ValueKind != JsonValueKind.Object
                || !root.TryGetProperty("tokens", out var tokens)
                || tokens.ValueKind != JsonValueKind.Object)
                return null;

            var token = GetString(tokens, "access_token");
            return string.IsNullOrEmpty(token)
                ? null
                : new BearerToken(token, GetString(tokens, "account_id"), ReadExpiry(token));
        }
        catch (JsonException)
        {
            return null;
        }
    }

    // access token 의 exp claim. JWT 가 아니거나 못 읽으면 null 이고, 그때는 서버 응답으로 판단한다.
    private static DateTimeOffset? ReadExpiry(string jwt)
    {
        if (DecodeJwtPayload(jwt) is not { } payloadBytes)
            return null;

        try
        {
            using var payload = JsonDocument.Parse(payloadBytes);
            var p = payload.RootElement;
            return p.ValueKind == JsonValueKind.Object
                   && p.TryGetProperty("exp", out var exp)
                   && exp.ValueKind == JsonValueKind.Number
                   && exp.TryGetInt64(out var seconds)
                ? DateTimeOffset.FromUnixTimeSeconds(seconds)
                : null;
        }
        catch (Exception ex) when (ex is JsonException or ArgumentOutOfRangeException)
        {
            return null;
        }
    }

    private static AuthInfo? FromTokens(JsonElement tokens)
    {
        string? accountId = GetString(tokens, "account_id");
        string? email = null, plan = null, userId = null;

        // #01. id_token 의 payload 에서 이메일 · 요금제 · 사용자 ID 를 읽는다
        var idToken = GetString(tokens, "id_token");
        if (idToken != null && DecodeJwtPayload(idToken) is { } payloadBytes)
        {
            try
            {
                using var payload = JsonDocument.Parse(payloadBytes);
                var p = payload.RootElement;
                if (p.ValueKind == JsonValueKind.Object)
                {
                    email = GetString(p, "email");
                    userId = GetString(p, "sub");
                    if (p.TryGetProperty(AuthClaim, out var auth) && auth.ValueKind == JsonValueKind.Object)
                    {
                        plan = GetString(auth, "chatgpt_plan_type");
                        userId = GetString(auth, "chatgpt_user_id") ?? userId;
                        accountId ??= GetString(auth, "chatgpt_account_id");
                    }
                }
            }
            catch (JsonException)
            {
                // payload 를 못 읽어도 account_id 만으로 구분한다
            }
        }

        // #02. 같은 사람의 개인 · 팀 작업 공간은 account_id 로 갈린다
        var who = userId ?? email;
        if (who == null && accountId == null)
            return null;

        var identity = $"chatgpt:{who?.ToLowerInvariant()}:{accountId}";
        return new AuthInfo(identity, email ?? accountId ?? who!, email, plan);
    }

    private static byte[]? DecodeJwtPayload(string jwt)
    {
        var parts = jwt.Split('.');
        if (parts.Length < 2)
            return null;

        try
        {
            return Base64Url.DecodeFromChars(parts[1]);
        }
        catch (FormatException)
        {
            return null;
        }
    }

    private static string? GetString(JsonElement obj, string name) =>
        obj.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.String ? value.GetString() : null;
}
