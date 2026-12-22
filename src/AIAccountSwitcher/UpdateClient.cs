using System.Diagnostics;
using System.Security.Cryptography;
using System.Text.Json;

namespace AIAccountSwitcher;

internal sealed record AppUpdate(Version Version, long Size, string Sha256);

/// <summary>공개 릴리스 전용 클라이언트. 계정이나 사용량 요청의 인증 정보는 사용하지 않는다.</summary>
internal sealed class UpdateClient(HttpClient http)
{
    private const string Repository = "logsim5295/AI-Account-Switcher";
    private const string Asset = "AIAccountSwitcher.exe";
    private const long MaxSize = 200L * 1024 * 1024;

    public static UpdateClient GitHub { get; } = new(new HttpClient(new HttpClientHandler { UseCookies = false })
    {
        MaxResponseContentBufferSize = 1024 * 1024,
        DefaultRequestHeaders = { { "User-Agent", $"AIAccountSwitcher/{TrayApp.AppVersion}" } },
    });

    public async Task<AppUpdate?> CheckAsync(Version current, CancellationToken token)
    {
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(token);
        timeout.CancelAfter(TimeSpan.FromSeconds(15));
        var json = await http.GetByteArrayAsync($"https://api.github.com/repos/{Repository}/releases/latest", timeout.Token);
        using var doc = JsonDocument.Parse(json);
        var release = doc.RootElement;
        if (release.GetProperty("draft").GetBoolean() || release.GetProperty("prerelease").GetBoolean())
            return null;

        var tag = release.GetProperty("tag_name").GetString();
        if (tag is null || !tag.StartsWith('v') || !Version.TryParse(tag[1..], out var version) ||
            version.Build < 0 || version.Revision >= 0 || tag != $"v{version}")
            throw new InvalidDataException("릴리스 버전 형식을 확인할 수 없습니다.");
        if (version <= current)
            return null;

        foreach (var file in release.GetProperty("assets").EnumerateArray())
        {
            if (file.GetProperty("name").GetString() != Asset || file.GetProperty("state").GetString() != "uploaded")
                continue;
            var size = file.GetProperty("size").GetInt64();
            var digest = file.GetProperty("digest").GetString();
            if (size > 0 && size <= MaxSize && digest is { Length: 71 } &&
                digest.StartsWith("sha256:", StringComparison.Ordinal) && digest[7..].All(char.IsAsciiHexDigit))
                return new AppUpdate(version, size, digest[7..]);
        }
        throw new InvalidDataException("검증할 수 있는 실행 파일이 릴리스에 없습니다.");
    }

    // API 응답의 임의 URL을 열지 않고 확인한 버전의 고정된 파일만 받는다.
    public async Task DownloadAsync(AppUpdate update, string destination, CancellationToken token)
    {
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(token);
        timeout.CancelAfter(TimeSpan.FromMinutes(5));
        var url = $"https://github.com/{Repository}/releases/download/v{update.Version}/{Asset}";
        using var response = await http.GetAsync(url, HttpCompletionOption.ResponseHeadersRead, timeout.Token).ConfigureAwait(false);
        response.EnsureSuccessStatusCode();
        await using var input = await response.Content.ReadAsStreamAsync(timeout.Token).ConfigureAwait(false);
        await using var output = new FileStream(destination, FileMode.CreateNew, FileAccess.Write, FileShare.None, 81920, true);
        using var hash = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
        var buffer = new byte[81920];
        int read;
        while ((read = await input.ReadAsync(buffer, timeout.Token).ConfigureAwait(false)) != 0)
        {
            if (output.Position + read > update.Size)
                throw new InvalidDataException("다운로드 크기가 릴리스와 다릅니다.");
            hash.AppendData(buffer, 0, read);
            await output.WriteAsync(buffer.AsMemory(0, read), timeout.Token).ConfigureAwait(false);
        }
        if (output.Position != update.Size ||
            !Convert.ToHexString(hash.GetHashAndReset()).Equals(update.Sha256, StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException("실행 파일의 크기 또는 SHA-256이 릴리스와 다릅니다.");
    }

    internal static void CheckExecutable(string path, Version version)
    {
        var file = FileVersionInfo.GetVersionInfo(path);
        if (file.OriginalFilename != "AIAccountSwitcher.dll" ||
            new Version(file.FileMajorPart, file.FileMinorPart, file.FileBuildPart) != version)
            throw new InvalidDataException("실행 파일의 제품 또는 버전이 릴리스와 다릅니다.");
    }
}
