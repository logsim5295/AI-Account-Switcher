using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;
using System.Runtime.InteropServices;
using System.Text.Json;
using Microsoft.Win32;

namespace AIAccountSwitcher;

// ───────────── 패널에 보일 내용 ─────────────

internal abstract record PanelItem;

/// <summary>구역 이름.</summary>
internal sealed record PanelHeading(string Text) : PanelItem;

/// <summary>계정 카드. Click 이 null 이면 누를 수 없다. More 는 이름 바꾸기 · 삭제 화면을 연다.</summary>
internal sealed record PanelCard(
    string Name, string? Detail, string? Plan, bool Active, Color Tint,
    IReadOnlyList<UsageBar> Bars, string? Note, Action? Click, Action? More) : PanelItem;

/// <summary>등록하지 않은 계정으로 로그인돼 있을 때 보이는 카드.</summary>
internal sealed record PanelLogin(string Label, Action? Register) : PanelItem;

internal sealed record PanelNote(string Text) : PanelItem;

internal sealed record PanelDivider : PanelItem;

/// <summary>한 줄 항목. Toggle 이 있으면 오른쪽에 스위치를 그린다.</summary>
internal sealed record PanelRow(
    string Glyph, string Text, string? Value = null, Action? Click = null, bool Danger = false, bool? Toggle = null) : PanelItem;

/// <summary>머리줄 오른쪽의 아이콘 버튼.</summary>
internal sealed record PanelButton(string Glyph, string Tip, Action Click);

/// <summary>
/// 패널 화면 하나. Status 는 머리줄 아래 안내 줄, Updated 는 머리줄 오른쪽의 흐린 글이다.
/// Footer 는 본문을 스크롤해도 패널 아래에 남는 항목이다.
/// </summary>
internal sealed record PanelPage(
    string Title, bool CanGoBack, IReadOnlyList<PanelItem> Items, IReadOnlyList<PanelButton> Buttons,
    string? Status = null, string? Updated = null, IReadOnlyList<PanelItem>? Footer = null);

/// <summary>Windows 아이콘 글꼴(Segoe Fluent Icons · Segoe MDL2 Assets)의 글자.</summary>
internal static class Glyph
{
    public const string Back = "\uE72B";
    public const string Refresh = "\uE72C";
    public const string Settings = "\uE713";
    public const string More = "\uE712";
    public const string Add = "\uE710";
    public const string Person = "\uE77B";
    public const string Edit = "\uE70F";
    public const string Delete = "\uE74D";
    public const string Start = "\uE768";
    public const string Color = "\uE790";
    public const string Folder = "\uE8B7";
    public const string Info = "\uE946";
    public const string Link = "\uE71B";
    public const string Download = "\uE896";
    public const string Quit = "\uE7E8";
}

// ───────────── 색 · 설정 ─────────────

internal enum ThemeMode { Auto, Light, Dark }

/// <summary>패널의 색.</summary>
internal sealed record Theme(
    Color Back, Color Card, Color Border, Color Hover, Color Text, Color Sub,
    Color Accent, Color OnAccent, Color Warn, Color Danger, Color Track, Color Tag)
{
    // 사용률이 이 값부터 막대 색을 바꾼다
    private const int WarnPercent = 70;
    private const int DangerPercent = 90;

    private const string PersonalizeKey = @"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    private const int DwmCornerPreference = 33;
    private const int DwmBorderColor = 34;
    private const int DwmRound = 2;

    public static readonly Theme Light = new(
        Back: Rgb(0xF3F3F3), Card: Rgb(0xFFFFFF), Border: Rgb(0xDCDCDC), Hover: Rgb(0xE8E8E8), Text: Rgb(0x1B1B1B), Sub: Rgb(0x5F5F5F),
        Accent: Rgb(0x005FB8), OnAccent: Rgb(0xFFFFFF), Warn: Rgb(0xC27C0E), Danger: Rgb(0xC42B1C), Track: Rgb(0xD6D6D6), Tag: Rgb(0xE6E6E6));

    public static readonly Theme Dark = new(
        Back: Rgb(0x202020), Card: Rgb(0x2B2B2B), Border: Rgb(0x3D3D3D), Hover: Rgb(0x383838), Text: Rgb(0xFFFFFF), Sub: Rgb(0xC5C5C5),
        Accent: Rgb(0x60CDFF), OnAccent: Rgb(0x000000), Warn: Rgb(0xF2C14E), Danger: Rgb(0xFF7B6E), Track: Rgb(0x484848), Tag: Rgb(0x3A3A3A));

    /// <summary>Windows 11 은 창 모서리를 둥글게 깎고 테두리도 그려 준다.</summary>
    public static bool RoundsWindows { get; } = Environment.OSVersion.Version.Build >= 22000;

    public static Theme For(ThemeMode mode) => mode switch
    {
        ThemeMode.Light => Light,
        ThemeMode.Dark => Dark,
        _ => AppsUseLight() ? Light : Dark,
    };

    public Color Bar(int percent) => percent >= DangerPercent ? Danger : percent >= WarnPercent ? Warn : Accent;

    /// <summary>창 모서리를 둥글게 하고 테두리 색을 맞춘다. Windows 10 에서는 아무 일도 하지 않는다.</summary>
    public void Frame(IntPtr handle)
    {
        if (!RoundsWindows)
            return;

        var round = DwmRound;
        _ = DwmSetWindowAttribute(handle, DwmCornerPreference, ref round, sizeof(int));
        var border = ColorTranslator.ToWin32(Border);
        _ = DwmSetWindowAttribute(handle, DwmBorderColor, ref border, sizeof(int));
    }

    private static Color Rgb(int value) => Color.FromArgb(0xFF, Color.FromArgb(value));

    private static bool AppsUseLight()
    {
        using var key = Registry.CurrentUser.OpenSubKey(PersonalizeKey);
        return key?.GetValue("AppsUseLightTheme") is not int value || value != 0;
    }

    [DllImport("dwmapi.dll")]
    private static extern int DwmSetWindowAttribute(IntPtr handle, int attribute, ref int value, int size);
}

/// <summary>패널의 설정. 데이터 폴더의 settings.json 에 둔다.</summary>
internal sealed class PanelSettings
{
    private readonly string _path;
    private ThemeMode _mode;
    private bool _autoStartSet;

    public PanelSettings(string path)
    {
        _path = path;
        (_mode, _autoStartSet) = Load(path);
    }

    public ThemeMode Mode
    {
        get => _mode;
        set
        {
            _mode = value;
            Save();
        }
    }

    /// <summary>
    /// Windows 시작 시 실행을 처음 한 번 기본으로 켰는지. 켠 뒤에는 사용자가 끈 선택을 그대로 둔다.
    /// </summary>
    public bool AutoStartSet
    {
        get => _autoStartSet;
        set
        {
            _autoStartSet = value;
            Save();
        }
    }

    private static (ThemeMode Mode, bool AutoStartSet) Load(string path)
    {
        try
        {
            using var doc = JsonDocument.Parse(File.ReadAllBytes(path));
            var root = doc.RootElement;
            if (root.ValueKind != JsonValueKind.Object)
                return (ThemeMode.Auto, false);

            var mode = root.TryGetProperty("theme", out var theme) && theme.ValueKind == JsonValueKind.String
                       && Enum.TryParse<ThemeMode>(theme.GetString(), out var parsed) && Enum.IsDefined(parsed)
                ? parsed
                : ThemeMode.Auto;
            var autoStartSet = root.TryGetProperty("autoStartSet", out var set) && set.ValueKind == JsonValueKind.True;
            return (mode, autoStartSet);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or JsonException)
        {
            return (ThemeMode.Auto, false);
        }
    }

    private void Save()
    {
        try
        {
            Directory.CreateDirectory(Path.GetDirectoryName(_path)!);
            AccountStore.WriteAtomic(_path, JsonSerializer.SerializeToUtf8Bytes(new { theme = _mode.ToString(), autoStartSet = _autoStartSet }));
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            AppLog.Write($"[설정] 저장 실패 {ex.Message}");
        }
    }
}

// ───────────── 패널 창 ─────────────

/// <summary>알림 영역 아이콘 곁에 뜨는 패널. 받은 화면을 그리고, 누른 자리의 동작을 부른다.</summary>
internal sealed class Flyout : Form
{
    // 치수는 모두 배율 100% 기준이다
    private const int PanelWidth = 360;
    private const int ScreenGap = 12;
    private const int Pad = 8;
    private const int HeaderHeight = 44;
    private const int StatusHeight = 38;
    private const int ButtonSize = 32;
    private const int HeadingHeight = 30;
    private const int CardPad = 12;
    private const int CardGap = 6;
    private const int AvatarSize = 28;
    private const int NameLine = 18;
    private const int DetailLine = 16;
    private const int BarLine = 18;
    private const int BarHeight = 4;
    private const int RowHeight = 36;
    private const int DividerHeight = 9;
    private const int NoteLine = 18;
    private const int WheelStep = 48;

    private const int ToolWindow = 0x80;
    private const int DropShadow = 0x20000;

    private const TextFormatFlags Plain = TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix;
    private const TextFormatFlags OneLine = Plain | TextFormatFlags.SingleLine | TextFormatFlags.VerticalCenter | TextFormatFlags.EndEllipsis;
    private const TextFormatFlags Centered = Plain | TextFormatFlags.SingleLine | TextFormatFlags.VerticalCenter | TextFormatFlags.HorizontalCenter;

    private static readonly string IconFamily = HasFont("Segoe Fluent Icons") ? "Segoe Fluent Icons" : "Segoe MDL2 Assets";

    /// <summary>
    /// 누를 수 있는 자리. Fixed 는 스크롤하지 않는 자리이고, 그중 Bottom 은 패널 아래에 붙은 자리다.
    /// Inner 는 카드 안의 작은 버튼이라 카드보다 먼저 잡힌다.
    /// </summary>
    private sealed record Zone(
        Rectangle Bounds, Action? Click, bool Fixed, PanelItem? Owner = null, bool Inner = false, string? Tip = null, string? Glyph = null,
        bool Bottom = false);

    private sealed record FontSet(Font Title, Font Body, Font Sub, Font Small, Font Avatar, Font Icon) : IDisposable
    {
        public void Dispose()
        {
            foreach (var font in new[] { Title, Body, Sub, Small, Avatar, Icon })
                font.Dispose();
        }
    }

    private readonly PanelSettings _settings;
    private readonly ToolTip _tip = new();
    private readonly List<Zone> _zones = [];
    private readonly List<(PanelItem Item, Rectangle Bounds)> _slots = [];
    private readonly List<(PanelItem Item, Rectangle Bounds)> _footSlots = [];
    private Func<PanelPage>? _home;
    private Func<PanelPage>? _source;
    private PanelPage? _page;
    private Theme _theme = Theme.Light;
    private FontSet? _fonts;
    private float _fontScale;
    private float _scale = 1;
    private float? _fixedScale;

    // 그리는 크기, 머리줄 높이, 아래 고정 영역 높이, 본문 높이, 스크롤한 양
    private Size _view;
    private int _top;
    private int _bottom;
    private int _contentHeight;
    private int _scroll;

    // 마우스가 올라간 자리, 누르기 시작한 자리, 키보드로 고른 자리
    private int _hot = -1;
    private int _pressed = -1;
    private int _focus = -1;

    // 패널을 붙일 화면과 자리
    private Rectangle _area;
    private int _anchor;
    private bool _fromBottom = true;

    public Flyout(PanelSettings settings)
    {
        _settings = settings;
        Text = "AI 계정 전환";
        FormBorderStyle = FormBorderStyle.None;
        StartPosition = FormStartPosition.Manual;
        AutoScaleMode = AutoScaleMode.None;
        ShowInTaskbar = false;
        TopMost = true;
        KeyPreview = true;
        SetStyle(
            ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw,
            true);
    }

    /// <summary>패널이 마지막으로 닫힌 때(Environment.TickCount64).</summary>
    public long HiddenAt { get; private set; }

    protected override CreateParams CreateParams
    {
        get
        {
            // Alt+Tab 목록에 나오지 않게 하고, 그림자를 단다
            var cp = base.CreateParams;
            cp.ExStyle |= ToolWindow;
            cp.ClassStyle |= DropShadow;
            return cp;
        }
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            _fonts?.Dispose();
            _tip.Dispose();
        }

        base.Dispose(disposing);
    }

    // ───────────── 열기 · 바꾸기 ─────────────

    /// <summary>cursor 곁에 첫 화면을 띄운다.</summary>
    public void ShowAt(Func<PanelPage> home, Point cursor)
    {
        _home = _source = home;
        _scroll = 0;
        _focus = -1;
        _area = Screen.FromPoint(cursor).WorkingArea;
        _anchor = cursor.X;
        _fromBottom = cursor.Y >= _area.Top + _area.Height / 2;

        // 배율은 창이 놓인 모니터를 따른다. 그래서 크기를 재기 전에 그 모니터로 먼저 옮긴다.
        _ = Handle;
        Location = _area.Location;
        Fill();
        Show();
        Activate();
    }

    /// <summary>같은 자리에서 다른 화면으로 바꾼다.</summary>
    public void Go(Func<PanelPage> source)
    {
        _source = source;
        _scroll = 0;
        _focus = -1;
        if (Visible)
            Fill();
    }

    /// <summary>떠 있으면 지금 화면을 새 값으로 다시 그린다.</summary>
    public void Reload()
    {
        if (Visible && _source != null)
            Fill();
    }

    /// <summary>
    /// 창을 띄우지 않고 그림으로 그린다. hot 은 마우스를 올린 것으로 칠 항목의 차례다.
    /// height 를 주면 그 높이(배율 100% 기준)까지만 쓰고, scroll 만큼 본문을 내린 모습을 그린다.
    /// </summary>
    internal Bitmap Preview(Func<PanelPage> source, float scale, Theme theme, int? hot = null, int? height = null, int scroll = 0)
    {
        _fixedScale = scale;
        _source = source;
        _theme = theme;
        _page = source();
        Arrange();
        var full = _top + _contentHeight + _bottom;
        _view = new Size(S(PanelWidth), height is { } limit ? Math.Min(full, S(limit)) : full);
        _scroll = Math.Clamp(S(scroll), 0, MaxScroll);
        _hot = hot is { } index ? _zones.FindIndex(z => z.Owner == _page.Items[index] && !z.Inner) : -1;

        // 그림에 바로 그리면 글자 가장자리가 검게 뭉개진다. 실제 창처럼 화면용 버퍼에 그린 뒤 옮긴다.
        var bitmap = new Bitmap(_view.Width, _view.Height, PixelFormat.Format32bppRgb);
        using var g = Graphics.FromImage(bitmap);
        using var buffer = BufferedGraphicsManager.Current.Allocate(g, new Rectangle(Point.Empty, _view));
        Draw(buffer.Graphics);
        buffer.Render(g);
        return bitmap;
    }

    private void Fill()
    {
        _theme = Theme.For(_settings.Mode);
        _page = _source!();
        Arrange();
        Place();
        _theme.Frame(Handle);
        SetHot(Visible ? Hit(PointToClient(Cursor.Position)) : -1);
        Invalidate();
    }

    private void GoHome()
    {
        if (_home != null)
            Go(_home);
    }

    // ───────────── 배치 ─────────────

    private int S(float value) => (int)Math.Round(value * _scale);

    /// <summary>항목마다 자리를 정하고 누를 수 있는 자리를 모은다. 본문의 세로 좌표는 머리줄 아래를 0 으로 센다.</summary>
    private void Arrange()
    {
        _scale = _fixedScale ?? (GetDpiForWindow(Handle) is > 0 and var dpi ? dpi / 96f : 1);
        EnsureFonts();
        var page = _page!;
        var fonts = _fonts!;
        _zones.Clear();
        _slots.Clear();
        var width = S(PanelWidth);

        // #01. 머리줄의 버튼
        var size = S(ButtonSize);
        var buttonTop = (S(HeaderHeight) - size) / 2;
        if (page.CanGoBack)
            _zones.Add(new Zone(new Rectangle(S(Pad), buttonTop, size, size), GoHome, Fixed: true, Tip: "뒤로", Glyph: Glyph.Back));
        var x = width - S(Pad);
        foreach (var button in page.Buttons.Reverse())
        {
            x -= size;
            _zones.Add(new Zone(new Rectangle(x, buttonTop, size, size), button.Click, Fixed: true, Tip: button.Tip, Glyph: button.Glyph));
        }

        _top = S(HeaderHeight) + (page.Status == null ? 0 : S(StatusHeight));

        // #02. 본문과 아래 고정 영역
        _contentHeight = Stack(page.Items, _slots, fonts, bottom: false) + S(Pad);
        _footSlots.Clear();
        _bottom = page.Footer is { Count: > 0 } footer ? Stack(footer, _footSlots, fonts, bottom: true) + S(Pad) : 0;

        // 자리가 줄었으면 사라진 자리를 가리키지 않게 한다
        if (_hot >= _zones.Count)
            _hot = -1;
        if (_focus >= _zones.Count)
            _focus = -1;
    }

    // 항목을 위에서부터 쌓고 쌓은 높이를 돌려준다. 세로 좌표는 그 영역의 맨 위를 0 으로 센다.
    private int Stack(IReadOnlyList<PanelItem> items, List<(PanelItem Item, Rectangle Bounds)> slots, FontSet fonts, bool bottom)
    {
        var inner = S(PanelWidth) - S(Pad) * 2;
        var y = 0;
        foreach (var item in items)
        {
            Rectangle box;
            switch (item)
            {
                case PanelCard card:
                    box = new Rectangle(S(Pad), y, inner, CardHeight(card));
                    if (card.Click != null || card.More != null)
                        _zones.Add(new Zone(box, card.Click, bottom, card, Bottom: bottom));
                    if (card.More != null)
                        _zones.Add(new Zone(MoreBox(card, box), card.More, bottom, card, Inner: true, Tip: "이름 바꾸기 · 삭제", Bottom: bottom));
                    y = box.Bottom + S(CardGap);
                    break;

                case PanelLogin login:
                    box = new Rectangle(S(Pad), y, inner, S(CardPad) * 2 + S(NameLine + DetailLine));
                    if (login.Register != null)
                        _zones.Add(new Zone(RegisterBox(box, fonts), login.Register, bottom, login, Inner: true, Bottom: bottom));
                    y = box.Bottom + S(CardGap);
                    break;

                case PanelRow row:
                    box = new Rectangle(S(Pad), y, inner, S(RowHeight));
                    if (row.Click != null)
                        _zones.Add(new Zone(box, row.Click, bottom, row, Bottom: bottom));
                    y = box.Bottom;
                    break;

                case PanelNote note:
                    var textWidth = inner - S(Pad) * 2;
                    box = new Rectangle(S(Pad) * 2, y + S(4), textWidth, Wrap(note.Text, fonts.Sub, textWidth).Count * S(NoteLine));
                    y = box.Bottom + S(8);
                    break;

                case PanelHeading:
                    box = new Rectangle(S(Pad) * 2, y, inner - S(Pad) * 2, S(HeadingHeight));
                    y = box.Bottom;
                    break;

                default:
                    box = new Rectangle(S(Pad), y, inner, S(DividerHeight));
                    y = box.Bottom;
                    break;
            }

            slots.Add((item, box));
        }

        return y;
    }

    private int TopHeight(PanelCard card) => card.Detail == null ? S(AvatarSize) : S(NameLine + DetailLine);

    private int CardHeight(PanelCard card)
    {
        var lines = card.Bars.Count > 0 ? card.Bars.Count : card.Note != null ? 1 : 0;
        return S(CardPad) * 2 + TopHeight(card) + (lines == 0 ? 0 : S(8) + lines * S(BarLine));
    }

    private Rectangle MoreBox(PanelCard card, Rectangle box)
    {
        var size = S(AvatarSize);
        return new Rectangle(box.Right - S(CardPad) - size + S(4), box.Y + S(CardPad) + (TopHeight(card) - size) / 2, size, size);
    }

    private Rectangle RegisterBox(Rectangle box, FontSet fonts)
    {
        var width = Measure("등록", fonts.Body) + S(28);
        var height = S(28);
        return new Rectangle(box.Right - S(CardPad) - width, box.Y + (box.Height - height) / 2, width, height);
    }

    /// <summary>화면 아래쪽 아이콘이면 아래 끝에, 위쪽이면 위 끝에 붙인다. 길면 화면 높이까지만 쓰고 스크롤한다.</summary>
    private void Place()
    {
        var gap = S(ScreenGap);
        var width = S(PanelWidth);
        var height = Math.Min(_top + _contentHeight + _bottom, _area.Height - gap * 2);
        var left = _area.Left + gap;
        var x = Math.Clamp(_anchor - width / 2, left, Math.Max(left, _area.Right - gap - width));
        var y = _fromBottom ? _area.Bottom - gap - height : _area.Top + gap;
        _view = new Size(width, height);
        Bounds = new Rectangle(x, y, width, height);
        _scroll = Math.Clamp(_scroll, 0, MaxScroll);
    }

    // 본문이 보이는 높이. 머리줄과 아래 고정 영역 사이다.
    private int BodyHeight => _view.Height - _top - _bottom;

    private int MaxScroll => Math.Max(0, _contentHeight - BodyHeight);

    private void EnsureFonts()
    {
        if (_fonts != null && Math.Abs(_fontScale - _scale) < 0.001f)
            return;

        _fonts?.Dispose();
        var family = SystemFonts.MessageBoxFont?.FontFamily.Name ?? "Segoe UI";
        Font Make(string name, float pixels, FontStyle style = FontStyle.Regular) => new(name, pixels * _scale, style, GraphicsUnit.Pixel);
        _fonts = new FontSet(
            Make(family, 14, FontStyle.Bold), Make(family, 13), Make(family, 12), Make(family, 11), Make(family, 12, FontStyle.Bold),
            Make(IconFamily, 16));
        _fontScale = _scale;
    }

    private static bool HasFont(string name)
    {
        using var fonts = new InstalledFontCollection();
        return fonts.Families.Any(f => f.Name == name);
    }

    // ───────────── 그리기 ─────────────

    protected override void OnPaintBackground(PaintEventArgs e)
    {
    }

    protected override void OnPaint(PaintEventArgs e) => Draw(e.Graphics);

    private void Draw(Graphics g)
    {
        g.Clear(_theme.Back);
        if (_page is not { } page || _fonts is not { } fonts)
            return;

        g.SmoothingMode = SmoothingMode.AntiAlias;
        var hot = _hot >= 0 ? _zones[_hot] : null;

        // #01. 본문. 스크롤한 만큼 올려 그린다.
        var footTop = _view.Height - _bottom;
        foreach (var (item, at) in _slots)
        {
            var box = at with { Y = at.Y + _top - _scroll };
            if (box.Bottom >= _top && box.Top <= footTop)
                DrawItem(g, fonts, item, box, hot);
        }

        // #02. 머리줄과 아래 고정 영역. 넘어온 본문을 덮는다.
        DrawHeader(g, fonts, page, hot);
        if (_bottom > 0)
        {
            using (var back = new SolidBrush(_theme.Back))
                g.FillRectangle(back, 0, footTop, _view.Width, _bottom);
            foreach (var (item, at) in _footSlots)
                DrawItem(g, fonts, item, at with { Y = at.Y + footTop }, hot);
        }

        // #03. 키보드로 고른 자리
        if (_focus >= 0)
            Stroke(g, OnScreen(_zones[_focus]), S(6), _theme.Accent, S(2));

        // #04. 스크롤 위치
        if (MaxScroll > 0)
        {
            var track = BodyHeight - S(8);
            var length = Math.Max(S(24), track * BodyHeight / _contentHeight);
            var offset = (track - length) * _scroll / MaxScroll;
            FillRound(g, new Rectangle(_view.Width - S(5), _top + S(4) + offset, S(3), length), S(2), _theme.Sub);
        }

        // #05. Windows 10 은 창 테두리를 그려 주지 않는다
        if (!Theme.RoundsWindows)
            Stroke(g, new Rectangle(Point.Empty, _view), 0, _theme.Border);
    }

    private void DrawItem(Graphics g, FontSet fonts, PanelItem item, Rectangle box, Zone? hot)
    {
        var over = hot?.Owner == item;
        switch (item)
        {
            case PanelCard card:
                DrawCard(g, fonts, card, box, over, over && hot!.Inner);
                break;
            case PanelLogin login:
                DrawLogin(g, fonts, login, box, over);
                break;
            case PanelRow row:
                DrawRow(g, fonts, row, box, over);
                break;
            case PanelNote note:
                var line = box with { Height = S(NoteLine) };
                foreach (var text in Wrap(note.Text, fonts.Sub, box.Width))
                {
                    DrawText(g, text, fonts.Sub, line, _theme.Sub);
                    line.Y += line.Height;
                }

                break;
            case PanelHeading heading:
                DrawText(g, heading.Text, fonts.Sub, box with { Y = box.Y + S(6), Height = box.Height - S(6) }, _theme.Sub);
                break;
            default:
                using (var rule = new SolidBrush(_theme.Border))
                    g.FillRectangle(rule, box.X + S(4), box.Y + box.Height / 2, box.Width - S(8), 1);
                break;
        }
    }

    private void DrawHeader(Graphics g, FontSet fonts, PanelPage page, Zone? hot)
    {
        using (var back = new SolidBrush(_theme.Back))
            g.FillRectangle(back, 0, 0, _view.Width, _top);

        var left = S(Pad) * 2;
        var right = _view.Width - S(Pad);
        foreach (var zone in _zones.Where(z => z.Glyph != null))
        {
            if (zone == hot)
                FillRound(g, zone.Bounds, S(6), _theme.Hover);
            TextRenderer.DrawText(g, zone.Glyph, fonts.Icon, zone.Bounds, _theme.Text, Centered);
            if (zone.Bounds.X < _view.Width / 2)
                left = zone.Bounds.Right + S(6);
            else
                right = Math.Min(right, zone.Bounds.X - S(4));
        }

        if (page.Updated != null)
        {
            var width = Measure(page.Updated, fonts.Sub);
            DrawText(g, page.Updated, fonts.Sub, new Rectangle(right - width, 0, width, S(HeaderHeight)), _theme.Sub);
            right -= width + S(8);
        }

        DrawText(g, page.Title, fonts.Title, new Rectangle(left, 0, right - left, S(HeaderHeight)), _theme.Text);

        if (page.Status != null)
        {
            var box = new Rectangle(S(Pad), S(HeaderHeight), _view.Width - S(Pad) * 2, S(StatusHeight) - S(6));
            FillRound(g, box, S(6), _theme.Tag);
            DrawText(g, page.Status, fonts.Sub, box with { X = box.X + S(CardPad), Width = box.Width - S(CardPad) * 2 }, _theme.Text);
        }
    }

    private void DrawCard(Graphics g, FontSet fonts, PanelCard card, Rectangle box, bool over, bool overMore)
    {
        // #01. 바탕과 테두리. 지금 쓰는 계정은 굵은 강조색 테두리다.
        FillRound(g, box, S(8), over && card.Click != null ? _theme.Hover : _theme.Card);
        if (card.Active)
            Stroke(g, box, S(8), _theme.Accent, S(2));
        else
            Stroke(g, box, S(8), _theme.Border);

        // #02. 이름 첫 글자를 넣은 동그라미
        var pad = S(CardPad);
        var topHeight = TopHeight(card);
        var avatar = new Rectangle(box.X + pad, box.Y + pad + (topHeight - S(AvatarSize)) / 2, S(AvatarSize), S(AvatarSize));
        using (var tint = new SolidBrush(card.Tint))
            g.FillEllipse(tint, avatar);
        var letter = card.Name.Trim() is { Length: > 0 } trimmed ? char.ToUpperInvariant(trimmed[0]).ToString() : "?";
        TextRenderer.DrawText(g, letter, fonts.Avatar, avatar, Color.White, Centered);

        // #03. 오른쪽: 더 보기 버튼 자리와 '사용 중'
        var right = box.Right - pad;
        if (card.More != null)
        {
            var more = MoreBox(card, box);
            if (overMore)
                FillRound(g, more, S(6), _theme.Track);
            TextRenderer.DrawText(g, Glyph.More, fonts.Icon, more, overMore ? _theme.Text : _theme.Sub, Centered);
            right = more.X - S(2);
        }

        var topRow = new Rectangle(avatar.Right + S(10), box.Y + pad, 0, topHeight);
        if (card.Active)
        {
            var width = Measure("사용 중", fonts.Small);
            DrawText(g, "사용 중", fonts.Small, topRow with { X = right - width, Width = width }, _theme.Accent);
            right -= width + S(8);
        }

        // #04. 이름과 요금제 표, 그 아래 이메일
        var nameHeight = card.Detail == null ? topHeight : S(NameLine);
        var tagWidth = card.Plan == null ? 0 : Measure(card.Plan, fonts.Small) + S(12);
        var nameWidth = Math.Min(Measure(card.Name, fonts.Body), right - topRow.X - (tagWidth == 0 ? 0 : tagWidth + S(6)));
        DrawText(g, card.Name, fonts.Body, new Rectangle(topRow.X, topRow.Y, nameWidth, nameHeight), _theme.Text);
        if (card.Plan != null)
        {
            var tag = new Rectangle(topRow.X + nameWidth + S(6), topRow.Y + (nameHeight - S(16)) / 2, tagWidth, S(16));
            FillRound(g, tag, S(4), _theme.Tag);
            TextRenderer.DrawText(g, card.Plan, fonts.Small, tag, _theme.Sub, Centered);
        }

        if (card.Detail != null)
            DrawText(g, card.Detail, fonts.Sub, new Rectangle(topRow.X, topRow.Y + S(NameLine), right - topRow.X, S(DetailLine)), _theme.Sub);

        // #05. 사용량 막대. 이름 칸과 숫자 칸은 가장 긴 글에 맞춘다.
        var y = box.Y + pad + topHeight + S(8);
        var line = new Rectangle(box.X + pad, y, box.Width - pad * 2, S(BarLine));
        if (card.Bars.Count == 0)
        {
            if (card.Note != null)
                DrawText(g, card.Note, fonts.Sub, line, _theme.Sub);
            return;
        }

        var values = card.Bars.Select(b => b.Reset == null ? $"{b.Percent}%" : $"{b.Percent}% · {b.Reset}").ToList();
        var labelWidth = card.Bars.Max(b => Measure(b.Label, fonts.Sub));
        var valueWidth = values.Max(v => Measure(v, fonts.Sub));
        for (var i = 0; i < card.Bars.Count; i++)
        {
            var bar = card.Bars[i];
            DrawText(g, bar.Label, fonts.Sub, line with { Width = labelWidth }, _theme.Sub);
            DrawText(g, values[i], fonts.Sub, line with { X = line.Right - valueWidth, Width = valueWidth }, _theme.Sub, TextFormatFlags.Right);

            var track = new Rectangle(
                line.X + labelWidth + S(10), line.Y + (line.Height - S(BarHeight)) / 2,
                line.Width - labelWidth - valueWidth - S(20), S(BarHeight));
            FillRound(g, track, S(2), _theme.Track);
            if (bar.Percent > 0)
                FillRound(g, track with { Width = Math.Max(track.Height, track.Width * bar.Percent / 100) }, S(2), _theme.Bar(bar.Percent));
            line.Y += S(BarLine);
        }
    }

    private void DrawLogin(Graphics g, FontSet fonts, PanelLogin login, Rectangle box, bool over)
    {
        Stroke(g, box, S(8), _theme.Sub, dashed: true);
        var pad = S(CardPad);
        var icon = new Rectangle(box.X + pad, box.Y + (box.Height - S(AvatarSize)) / 2, S(AvatarSize), S(AvatarSize));
        TextRenderer.DrawText(g, Glyph.Person, fonts.Icon, icon, _theme.Sub, Centered);

        var right = box.Right - pad;
        if (login.Register != null)
        {
            var button = RegisterBox(box, fonts);
            FillRound(g, button, S(4), over ? _theme.Hover : _theme.Card);
            Stroke(g, button, S(4), _theme.Border);
            TextRenderer.DrawText(g, "등록", fonts.Body, button, _theme.Text, Centered);
            right = button.X - S(8);
        }

        var x = icon.Right + S(10);
        DrawText(g, "등록 안 된 로그인", fonts.Body, new Rectangle(x, box.Y + pad, right - x, S(NameLine)), _theme.Text);
        DrawText(g, login.Label, fonts.Sub, new Rectangle(x, box.Y + pad + S(NameLine), right - x, S(DetailLine)), _theme.Sub);
    }

    private void DrawRow(Graphics g, FontSet fonts, PanelRow row, Rectangle box, bool over)
    {
        if (over)
            FillRound(g, box, S(6), _theme.Hover);

        var color = row.Danger ? _theme.Danger : _theme.Text;
        var icon = new Rectangle(box.X + S(8), box.Y, S(AvatarSize), box.Height);
        TextRenderer.DrawText(g, row.Glyph, fonts.Icon, icon, row.Danger ? color : _theme.Sub, Centered);

        var right = box.Right - S(CardPad);
        if (row.Toggle is { } on)
        {
            // 켜면 강조색 바탕에 손잡이가 오른쪽, 끄면 테두리만 있고 손잡이가 왼쪽이다
            var track = new Rectangle(right - S(36), box.Y + (box.Height - S(18)) / 2, S(36), S(18));
            var knob = S(10);
            if (on)
                FillRound(g, track, track.Height / 2, _theme.Accent);
            else
                Stroke(g, track, track.Height / 2, _theme.Sub);
            using var brush = new SolidBrush(on ? _theme.OnAccent : _theme.Sub);
            g.FillEllipse(brush, on ? track.Right - knob - S(4) : track.X + S(4), track.Y + (track.Height - knob) / 2, knob, knob);
            right = track.X - S(8);
        }
        else if (row.Value != null)
        {
            var width = Measure(row.Value, fonts.Sub);
            DrawText(g, row.Value, fonts.Sub, new Rectangle(right - width, box.Y, width, box.Height), _theme.Sub);
            right -= width + S(8);
        }

        DrawText(g, row.Text, fonts.Body, new Rectangle(icon.Right + S(6), box.Y, right - icon.Right - S(6), box.Height), color);
    }

    private static void DrawText(Graphics g, string text, Font font, Rectangle box, Color color, TextFormatFlags align = TextFormatFlags.Left) =>
        TextRenderer.DrawText(g, text, font, box, color, OneLine | align);

    private static int Measure(string text, Font font) =>
        TextRenderer.MeasureText(text, font, new Size(int.MaxValue, int.MaxValue), Plain | TextFormatFlags.SingleLine).Width;

    // 낱말 사이에서만 줄을 바꾼다. Windows 의 줄바꿈은 한글을 글자 중간에서 자른다.
    private static List<string> Wrap(string text, Font font, int width)
    {
        var lines = new List<string>();
        var line = "";
        foreach (var word in text.Split(' ', StringSplitOptions.RemoveEmptyEntries))
        {
            var longer = line.Length == 0 ? word : $"{line} {word}";
            if (line.Length > 0 && Measure(longer, font) > width)
            {
                lines.Add(line);
                line = word;
            }
            else
            {
                line = longer;
            }
        }

        if (line.Length > 0)
            lines.Add(line);
        return lines;
    }

    private static GraphicsPath RoundPath(Rectangle box, int radius)
    {
        var path = new GraphicsPath();
        var d = Math.Min(radius * 2, Math.Min(box.Width, box.Height));
        if (d <= 0)
        {
            path.AddRectangle(box);
            return path;
        }

        path.AddArc(box.X, box.Y, d, d, 180, 90);
        path.AddArc(box.Right - d, box.Y, d, d, 270, 90);
        path.AddArc(box.Right - d, box.Bottom - d, d, d, 0, 90);
        path.AddArc(box.X, box.Bottom - d, d, d, 90, 90);
        path.CloseFigure();
        return path;
    }

    private static void FillRound(Graphics g, Rectangle box, int radius, Color color)
    {
        using var path = RoundPath(box, radius);
        using var brush = new SolidBrush(color);
        g.FillPath(brush, path);
    }

    // 선이 칸 밖으로 나가지 않게 굵기만큼 안쪽에 그린다
    private static void Stroke(Graphics g, Rectangle box, int radius, Color color, int width = 1, bool dashed = false)
    {
        width = Math.Max(1, width);
        var inside = new Rectangle(box.X + width / 2, box.Y + width / 2, box.Width - width, box.Height - width);
        using var path = RoundPath(inside, radius);
        using var pen = new Pen(color, width);
        if (dashed)
            pen.DashPattern = [4, 3];
        g.DrawPath(pen, path);
    }

    // ───────────── 마우스 · 키보드 ─────────────

    private Rectangle OnScreen(Zone zone) =>
        zone.Bottom ? zone.Bounds with { Y = zone.Bounds.Y + _view.Height - _bottom }
        : zone.Fixed ? zone.Bounds
        : zone.Bounds with { Y = zone.Bounds.Y + _top - _scroll };

    // 뒤에 넣은 자리(카드 안의 버튼)를 먼저 본다
    private int Hit(Point point)
    {
        for (var i = _zones.Count - 1; i >= 0; i--)
        {
            var zone = _zones[i];
            // 본문의 자리는 머리줄과 아래 고정 영역에 가려진 곳에서는 잡히지 않는다
            if ((zone.Fixed || (point.Y >= _top && point.Y < _view.Height - _bottom)) && OnScreen(zone).Contains(point))
                return i;
        }

        return -1;
    }

    private void SetHot(int index)
    {
        if (index == _hot)
            return;

        _hot = index;
        var zone = index >= 0 ? _zones[index] : null;
        Cursor = zone?.Click != null ? Cursors.Hand : Cursors.Default;
        _tip.SetToolTip(this, zone?.Tip);
        Invalidate();
    }

    protected override void OnMouseMove(MouseEventArgs e)
    {
        base.OnMouseMove(e);
        SetHot(Hit(e.Location));
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        base.OnMouseLeave(e);
        SetHot(-1);
    }

    protected override void OnMouseDown(MouseEventArgs e)
    {
        base.OnMouseDown(e);
        _pressed = e.Button == MouseButtons.Left ? Hit(e.Location) : -1;
    }

    protected override void OnMouseUp(MouseEventArgs e)
    {
        base.OnMouseUp(e);
        var index = Hit(e.Location);
        var click = e.Button == MouseButtons.Left && index >= 0 && index == _pressed ? _zones[index].Click : null;
        _pressed = -1;
        click?.Invoke();
    }

    protected override void OnMouseWheel(MouseEventArgs e)
    {
        base.OnMouseWheel(e);
        var scroll = Math.Clamp(_scroll - Math.Sign(e.Delta) * S(WheelStep), 0, MaxScroll);
        if (scroll == _scroll)
            return;

        _scroll = scroll;
        SetHot(Hit(e.Location));
        Invalidate();
    }

    protected override bool ProcessCmdKey(ref Message msg, Keys keyData)
    {
        switch (keyData)
        {
            case Keys.Escape:
                if (_page?.CanGoBack == true)
                    GoHome();
                else
                    Hide();
                return true;
            case Keys.Down:
            case Keys.Tab:
                MoveFocus(1);
                return true;
            case Keys.Up:
            case Keys.Shift | Keys.Tab:
                MoveFocus(-1);
                return true;
            case Keys.Enter or Keys.Space when _focus >= 0:
                _zones[_focus].Click?.Invoke();
                return true;
            default:
                return base.ProcessCmdKey(ref msg, keyData);
        }
    }

    // 누를 수 있는 자리만 돌아가며 고른다. 화면 밖이면 보이게 스크롤한다.
    private void MoveFocus(int step)
    {
        var count = _zones.Count;
        var start = _focus >= 0 ? _focus : step > 0 ? -1 : 0;
        for (var i = 1; i <= count; i++)
        {
            var index = ((start + step * i) % count + count) % count;
            var zone = _zones[index];
            if (zone.Click == null)
                continue;

            _focus = index;
            if (!zone.Fixed && zone.Bounds.Top < _scroll)
                _scroll = zone.Bounds.Top;
            else if (!zone.Fixed && zone.Bounds.Bottom > _scroll + BodyHeight)
                _scroll = zone.Bounds.Bottom - BodyHeight;
            _scroll = Math.Clamp(_scroll, 0, MaxScroll);
            Invalidate();
            return;
        }
    }

    protected override void OnDeactivate(EventArgs e)
    {
        base.OnDeactivate(e);
        Hide();
    }

    protected override void OnVisibleChanged(EventArgs e)
    {
        base.OnVisibleChanged(e);
        if (Visible)
            return;

        HiddenAt = Environment.TickCount64;
        _focus = -1;
        _pressed = -1;
        SetHot(-1);
    }

    protected override void OnDpiChanged(DpiChangedEventArgs e)
    {
        base.OnDpiChanged(e);
        if (Visible && _source != null)
            Fill();
    }

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr handle);
}
