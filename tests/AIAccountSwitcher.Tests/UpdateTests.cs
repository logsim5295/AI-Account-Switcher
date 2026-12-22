using System.Net;
using System.Security.Cryptography;
using System.Text.Json;
using Xunit;

namespace AIAccountSwitcher.Tests;

public sealed class UpdateTests : IDisposable
{
    private static readonly byte[] Bytes = [1, 2, 3, 4];
    private static readonly string Hash = Convert.ToHexString(SHA256.HashData(Bytes));
    private static readonly Version Current = new(1, 9, 0);
    private readonly DirectoryInfo _dir = Directory.CreateTempSubdirectory("ai-switcher-update-");

    public void Dispose() => _dir.Delete(recursive: true);

    private sealed class Source(Func<HttpRequestMessage, HttpResponseMessage> respond) : HttpMessageHandler
    {
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken token)
        {
            Assert.Null(request.Headers.Authorization);
            Assert.Equal(HttpMethod.Get, request.Method);
            return Task.FromResult(respond(request));
        }
    }

    private static HttpClient Release(string tag, bool draft = false, bool preview = false,
        string name = "AIAccountSwitcher.exe", string? digest = null, string state = "uploaded")
    {
        var json = JsonSerializer.Serialize(new
        {
            tag_name = tag, draft, prerelease = preview,
            assets = new[] { new { name, state, size = Bytes.Length, digest = digest ?? "sha256:" + Hash,
                browser_download_url = "https://example.invalid/other.exe" } },
        });
        return new HttpClient(new Source(request =>
        {
            Assert.Equal("https://api.github.com/repos/logsim5295/AI-Account-Switcher/releases/latest",
                request.RequestUri!.AbsoluteUri);
            return new HttpResponseMessage(HttpStatusCode.OK) { Content = new StringContent(json) };
        }));
    }

    [Theory]
    [InlineData("v1.9.0", false, false)]
    [InlineData("v1.8.99", false, false)]
    [InlineData("v2.0.0", true, false)]
    [InlineData("v2.0.0-rc.1", false, true)]
    public async Task No_update_for_old_current_draft_or_preview_versions(string tag, bool draft, bool preview)
    {
        using var http = Release(tag, draft, preview);
        Assert.Null(await new UpdateClient(http).CheckAsync(Current, default));
    }

    [Fact]
    public async Task Check_reads_only_metadata_and_compares_versions_numerically()
    {
        using var http = Release("v1.10.0");
        var update = await new UpdateClient(http).CheckAsync(Current, default);
        Assert.Equal(new AppUpdate(new Version(1, 10, 0), Bytes.Length, Hash), update);
    }

    [Theory]
    [InlineData("v2.0", "AIAccountSwitcher.exe", null, "uploaded")]
    [InlineData("v2.0.0", "other.exe", null, "uploaded")]
    [InlineData("v2.0.0", "AIAccountSwitcher.exe", "sha256:bad", "uploaded")]
    [InlineData("v2.0.0", "AIAccountSwitcher.exe", null, "open")]
    public async Task Invalid_release_cannot_be_installed(string tag, string name, string? digest, string state)
    {
        using var http = Release(tag, name: name, digest: digest, state: state);
        await Assert.ThrowsAsync<InvalidDataException>(() => new UpdateClient(http).CheckAsync(Current, default));
    }

    [Theory]
    [InlineData(4, true)]
    [InlineData(5, true)]
    [InlineData(3, true)]
    [InlineData(4, false)]
    public async Task Download_pins_the_requested_release_and_requires_exact_size_and_digest(int size, bool validHash)
    {
        using var http = new HttpClient(new Source(request =>
        {
            Assert.Equal("https://github.com/logsim5295/AI-Account-Switcher/releases/download/v2.0.0/AIAccountSwitcher.exe",
                request.RequestUri!.AbsoluteUri);
            return new HttpResponseMessage(HttpStatusCode.OK) { Content = new ByteArrayContent(Bytes) };
        }));
        var update = new AppUpdate(new Version(2, 0, 0), size, validHash ? Hash : new string('0', 64));
        var path = Path.Combine(_dir.FullName, "staged");
        Task Download() => new UpdateClient(http).DownloadAsync(update, path, default);
        if (validHash && size == Bytes.Length)
        {
            await Download();
            Assert.Equal(Bytes, File.ReadAllBytes(path));
        }
        else
        {
            await Assert.ThrowsAsync<InvalidDataException>(Download);
        }
    }

    [Fact]
    public void Restart_signal_only_notifies_the_waiting_installer()
    {
        var id = Guid.NewGuid().ToString("N");
        using var ready = new EventWaitHandle(false, EventResetMode.ManualReset, @"Local\AIAccountSwitcher.Update." + id);
        UpdateInstaller.SignalStartup([]);
        UpdateInstaller.SignalStartup(["--after-update", Guid.NewGuid().ToString("N")]);
        Assert.False(ready.WaitOne(0));
        UpdateInstaller.SignalStartup(["--after-update", id]);
        Assert.True(ready.WaitOne(0));
    }

    [Fact]
    public async Task Missing_download_leaves_the_existing_executable_in_place()
    {
        var exe = Path.Combine(_dir.FullName, "existing.exe");
        File.WriteAllText(exe, "old");
        await Assert.ThrowsAsync<FileNotFoundException>(() =>
            UpdateInstaller.ReplaceAsync(exe, exe + ".missing", _ => throw new InvalidOperationException()));
        Assert.Equal("old", File.ReadAllText(exe));
    }

    [Fact]
    public void Reject_unrelated_or_wrong_version_files()
    {
        var version = Version.Parse(TrayApp.AppVersion);
        UpdateClient.CheckExecutable(typeof(TrayApp).Assembly.Location, version);
        Assert.Throws<InvalidDataException>(() => UpdateClient.CheckExecutable(typeof(UpdateTests).Assembly.Location, version));
        Assert.Throws<InvalidDataException>(() => UpdateClient.CheckExecutable(typeof(TrayApp).Assembly.Location, new Version(99, 0, 0)));
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task Update_preserves_the_path_and_rolls_back_if_restart_fails(bool starts)
    {
        var exe = Path.Combine(_dir.FullName, "내 앱.exe");
        var staged = exe + ".download";
        File.WriteAllText(exe, "old");
        File.Copy(exe, exe + ".previous.exe");
        File.WriteAllText(staged, "new");
        Task Install() => UpdateInstaller.ReplaceAsync(exe, staged, path =>
        {
            Assert.Equal(exe, path);
            Assert.Equal("new", File.ReadAllText(path));
            return starts ? Task.CompletedTask : Task.FromException(new IOException("start failed"));
        });

        if (starts)
        {
            await Install();
            Assert.Equal("new", File.ReadAllText(exe));
            Assert.Equal("old", File.ReadAllText(exe + ".previous.exe"));
        }
        else
        {
            await Assert.ThrowsAsync<IOException>(Install);
            Assert.Equal("old", File.ReadAllText(exe));
        }
    }
}
