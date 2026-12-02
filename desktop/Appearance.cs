using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Text.RegularExpressions;
using System.Web.Script.Serialization;
using System.Windows.Forms;
using Microsoft.Win32;

namespace Noise.Desktop
{
    internal sealed class CustomTheme
    {
        public string Name, Canvas, Accent;
        public bool Valid() {
            return !String.IsNullOrWhiteSpace(Name) && Name.Length <= 40 &&
                Regex.IsMatch(Canvas ?? "", "^#[0-9a-fA-F]{6}$") && Regex.IsMatch(Accent ?? "", "^#[0-9a-fA-F]{6}$");
        }
    }
    internal sealed class AppearanceSettings
    {
        public string Selected = "System";
        public List<CustomTheme> Themes = new List<CustomTheme>();
    }
    internal sealed class Palette
    {
        public Color Canvas, Rail, Bar, Field, Raised, Text, Muted, Accent, Link, Line;
        public Color ServerRail, Roster, Dock, SelfStrip, Tile, TileHover, Control, ControlHover, Elevated;
        public Color Hairline, StrongLine, TextSecondary, TextDim, Stream;
        public bool IsDark { get { return Ink(Canvas) == Color.White; } }
        public Color Danger { get { return IsDark ? Color.FromArgb(239, 100, 97) : Color.FromArgb(176, 44, 48); } }
        public Color Voice { get { return IsDark ? Color.FromArgb(77, 212, 138) : Color.FromArgb(40, 128, 78); } }
        public Color BrandInk { get { return Ink(Accent) == Color.Black ? Color.FromArgb(28, 21, 15) : Color.White; } }

        public Palette(string canvas, string rail, string bar, string field, string raised, string text, string muted, string accent)
        {
            Canvas = Hex(canvas); Rail = Hex(rail); Bar = Hex(bar); Field = Hex(field);
            Raised = Hex(raised); Text = Hex(text); Muted = Hex(muted); Accent = Hex(accent); Link = Accent;
            DeriveStudioTokens();
        }
        void DeriveStudioTokens()
        {
            bool dark = IsDark;
            Line = Mix(Canvas, Text, dark ? .11 : .14);
            Hairline = Mix(Canvas, Text, dark ? .07 : .09);
            StrongLine = Mix(Canvas, Text, dark ? .18 : .22);
            ServerRail = Mix(Bar, Rail, .28);
            Roster = Mix(Rail, Canvas, .35);
            Dock = Mix(Canvas, Bar, .2);
            SelfStrip = Mix(Bar, Canvas, .35);
            Tile = Raised;
            TileHover = Mix(Raised, Text, dark ? .05 : .04);
            Control = Mix(Canvas, Raised, .7);
            ControlHover = Mix(Control, Text, dark ? .07 : .06);
            Elevated = Mix(Raised, Text, dark ? .05 : .04);
            TextSecondary = Mix(Text, Muted, .5);
            TextDim = Mix(Muted, Canvas, .28);
            Stream = dark ? Color.FromArgb(242, 139, 80) : Color.FromArgb(196, 86, 26);
        }
        static Color Hex(string hex) { return ColorTranslator.FromHtml(hex); }
        internal static Color Mix(Color a, Color b, double amount) {
            return Color.FromArgb(
                Math.Max(0, Math.Min(255, (int)Math.Round(a.R + (b.R - a.R) * amount))),
                Math.Max(0, Math.Min(255, (int)Math.Round(a.G + (b.G - a.G) * amount))),
                Math.Max(0, Math.Min(255, (int)Math.Round(a.B + (b.B - a.B) * amount))));
        }
        static double Linear(byte v) { return v <= 10 ? v / 3294.6 : Math.Pow((v / 255.0 + .055) / 1.055, 2.4); }
        static double Luminance(Color c) { return .2126 * Linear(c.R) + .7152 * Linear(c.G) + .0722 * Linear(c.B); }
        static double Contrast(Color a, Color b) {
            double x = Luminance(a), y = Luminance(b); return (Math.Max(x, y) + .05) / (Math.Min(x, y) + .05);
        }
        static Color Readable(Color color, Color surface, Color ink) {
            for (int step = 0; step < 20; step++) {
                var test = Mix(color, ink, step / 20.0);
                if (Contrast(test, surface) >= 4.5) return test;
            }
            return ink;
        }
        public static Color Ink(Color c) {
            double luminance = .2126 * Linear(c.R) + .7152 * Linear(c.G) + .0722 * Linear(c.B);
            return 1.05 / (luminance + .05) >= (luminance + .05) / .05 ? Color.White : Color.Black;
        }
        public static Palette For(string name, CustomTheme custom)
        {
            if (custom != null) {
                var p = new Palette(custom.Canvas, custom.Canvas, custom.Canvas, custom.Canvas, custom.Canvas, "#ffffff", "#ffffff", custom.Accent);
                var ink = Ink(p.Canvas); var depth = ink == Color.White ? Color.Black : Color.White;
                Func<double, Color> tint = amount => {
                    var value = Mix(p.Canvas, ink, amount);
                    return Contrast(value, ink) >= 4.5 ? value : Mix(p.Canvas, depth, amount);
                };
                p.Bar = Mix(p.Canvas, depth, .22); p.Rail = Mix(p.Canvas, depth, .12); p.Raised = tint(.06); p.Field = tint(.035);
                var hardest = new[] { p.Canvas, p.Raised, tint(.10), tint(.14), p.Rail }.OrderBy(c => Contrast(c, ink)).First();
                p.Text = Readable(Mix(ink, p.Canvas, .06), hardest, ink); p.Muted = Readable(Mix(p.Canvas, ink, .68), hardest, ink);
                p.Link = Readable(p.Accent, hardest, ink);
                p.DeriveStudioTokens();
                p.Line = Mix(p.Canvas, ink, .17);
                return p;
            }
            if (name == "System") {
                var light = Registry.GetValue(@"HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "AppsUseLightTheme", 1);
                name = Object.Equals(light, 0) ? "Dark" : "Light";
            }
            if (name == "Light") {
                var p = new Palette("#fdfcfb", "#f5f4f2", "#efeeec", "#ffffff", "#ffffff", "#212326", "#646a73", "#97500d") { Link = Hex("#854911") };
                p.ServerRail = Hex("#eae8e5"); p.Roster = Hex("#f7f6f4"); p.Dock = Hex("#f2f1ef"); p.SelfStrip = Hex("#ecebe8");
                p.Tile = Hex("#ffffff"); p.TileHover = Hex("#f6f5f2"); p.Control = Hex("#f3f2ef"); p.ControlHover = Hex("#e9e7e3");
                p.Elevated = Hex("#e8e6e2"); p.TextSecondary = Hex("#4a5058"); p.TextDim = Hex("#858b94");
                return p;
            }
            if (name == "Nord") {
                var p = new Palette("#2e3440", "#323946", "#2b303b", "#363d4b", "#3b4252", "#eceff4", "#a9b3c6", "#88c0d0");
                p.TextSecondary = Hex("#d8dee9"); p.Elevated = Hex("#434c5e"); p.Tile = Hex("#353c4a");
                p.Control = Hex("#394150"); p.ControlHover = Hex("#434c5e");
                return p;
            }
            // Approved compact studio neutral palette (warm graphite)
            var dark = new Palette("#111317", "#14161A", "#0D0E10", "#17191F", "#222630", "#F1F2F4", "#6E7583", "#FFB562") { Link = Hex("#FFB562") };
            dark.ServerRail = Hex("#101114");
            dark.Roster = Hex("#131519");
            dark.Dock = Hex("#111317");
            dark.SelfStrip = Hex("#0F1014");
            dark.Tile = Hex("#181B21");
            dark.TileHover = Hex("#1E222A");
            dark.Control = Hex("#1B1E25");
            dark.ControlHover = Hex("#252933");
            dark.Elevated = Hex("#222630");
            dark.TextSecondary = Hex("#A6ACB8");
            dark.TextDim = Hex("#525866");
            dark.Hairline = Mix(dark.Canvas, dark.Text, .068);
            dark.Line = Mix(dark.Canvas, dark.Text, .105);
            dark.StrongLine = Mix(dark.Canvas, dark.Text, .18);
            dark.Stream = Hex("#F28B50");
            return dark;
        }
    }

    internal static class StudioIcons
    {
        public static void Draw(Graphics g, string icon, Rectangle bounds, Color color, float strokeWidth = 1.6f)
        {
            var state = g.Save();
            g.SmoothingMode = SmoothingMode.AntiAlias;
            float size = Math.Min(bounds.Width, bounds.Height);
            float scale = size / 20f;
            g.TranslateTransform(bounds.X + (bounds.Width - size) / 2f, bounds.Y + (bounds.Height - size) / 2f);
            g.ScaleTransform(scale, scale);
            using (var p = new Pen(color, strokeWidth)) {
                p.StartCap = p.EndCap = LineCap.Round; p.LineJoin = LineJoin.Round;
                if (icon == "speaker" || icon == "speaker-short") {
                    var body = new PointF[] {
                        new PointF(3.5f, 7.75f), new PointF(6.1f, 7.75f), new PointF(10f, 4.5f),
                        new PointF(10f, 15.5f), new PointF(6.1f, 12.25f), new PointF(3.5f, 12.25f),
                        new PointF(2.5f, 11.25f), new PointF(2.5f, 8.75f)
                    };
                    g.DrawPolygon(p, body);
                    g.DrawArc(p, 10.6f, 6.2f, 4.2f, 7.6f, -52, 104);
                    if (icon == "speaker") g.DrawArc(p, 11.4f, 4.0f, 6.2f, 12.0f, -52, 104);
                } else if (icon == "speaker-off") {
                    var body = new PointF[] {
                        new PointF(3.5f, 7.75f), new PointF(6.1f, 7.75f), new PointF(10f, 4.5f),
                        new PointF(10f, 15.5f), new PointF(6.1f, 12.25f), new PointF(3.5f, 12.25f),
                        new PointF(2.5f, 11.25f), new PointF(2.5f, 8.75f)
                    };
                    g.DrawPolygon(p, body);
                    g.DrawLine(p, 13.2f, 7.8f, 17.4f, 12.0f);
                    g.DrawLine(p, 17.4f, 7.8f, 13.2f, 12.0f);
                } else if (icon == "hash") {
                    g.DrawLine(p, 7.8f, 3.5f, 6.2f, 16.5f);
                    g.DrawLine(p, 13.8f, 3.5f, 12.2f, 16.5f);
                    g.DrawLine(p, 3.8f, 7.5f, 16.6f, 7.5f);
                    g.DrawLine(p, 3.2f, 12.5f, 16.0f, 12.5f);
                } else if (icon == "mic" || icon == "mic-off") {
                    g.DrawArc(p, 7.4f, 2.8f, 5.2f, 5.2f, 180, 180);
                    g.DrawLine(p, 7.4f, 5.4f, 7.4f, 8.8f);
                    g.DrawLine(p, 12.6f, 5.4f, 12.6f, 8.8f);
                    g.DrawArc(p, 7.4f, 6.2f, 5.2f, 5.2f, 0, 180);
                    g.DrawArc(p, 4.8f, 4.3f, 10.4f, 10.4f, 0, 180);
                    g.DrawLine(p, 10f, 14.7f, 10f, 17.2f);
                    if (icon == "mic") g.DrawLine(p, 7.5f, 17.2f, 12.5f, 17.2f);
                    else g.DrawLine(p, 3.5f, 3.5f, 16.5f, 16.5f);
                } else if (icon == "headset" || icon == "headset-off") {
                    g.DrawArc(p, 3.5f, 3.8f, 13f, 13f, 180, 180);
                    g.DrawRectangle(p, 2.6f, 11.2f, 3.1f, 5.2f);
                    g.DrawRectangle(p, 14.3f, 11.2f, 3.1f, 5.2f);
                    if (icon == "headset-off") g.DrawLine(p, 3.2f, 3.2f, 16.8f, 16.8f);
                } else if (icon == "share" || icon == "screen") {
                    g.DrawRectangle(p, 2.5f, 3.5f, 15f, 10.5f);
                    g.DrawLine(p, 7f, 16.8f, 13f, 16.8f);
                    g.DrawLine(p, 10f, 14f, 10f, 16.8f);
                    if (icon == "share") {
                        g.DrawLine(p, 10f, 11.2f, 10f, 6.8f);
                        g.DrawLines(p, new[] { new PointF(8f, 8.8f), new PointF(10f, 6.8f), new PointF(12f, 8.8f) });
                    }
                } else if (icon == "sliders") {
                    g.DrawLine(p, 3.5f, 6f, 12.2f, 6f); g.DrawLine(p, 15.6f, 6f, 16.8f, 6f);
                    g.DrawEllipse(p, 12.3f, 4.4f, 3.2f, 3.2f);
                    g.DrawLine(p, 3.5f, 10f, 6.3f, 10f); g.DrawLine(p, 9.7f, 10f, 16.5f, 10f);
                    g.DrawEllipse(p, 6.4f, 8.4f, 3.2f, 3.2f);
                    g.DrawLine(p, 3.5f, 14f, 10.3f, 14f); g.DrawLine(p, 13.7f, 14f, 16.5f, 14f);
                    g.DrawEllipse(p, 10.4f, 12.4f, 3.2f, 3.2f);
                } else if (icon == "leave") {
                    g.DrawArc(p, 2.8f, 7.6f, 14.4f, 8.4f, 190, 160);
                    g.DrawLine(p, 2.9f, 12.0f, 5.4f, 13.6f); g.DrawLine(p, 5.4f, 13.6f, 7.1f, 10.4f);
                    g.DrawLine(p, 17.1f, 12.0f, 14.6f, 13.6f); g.DrawLine(p, 14.6f, 13.6f, 12.9f, 10.4f);
                } else if (icon == "invite") {
                    g.DrawArc(p, 2.5f, 12.0f, 10.0f, 8.5f, 180, 180);
                    g.DrawEllipse(p, 4.8f, 3.8f, 5.4f, 5.4f);
                    g.DrawLine(p, 15.5f, 7.0f, 15.5f, 11.5f);
                    g.DrawLine(p, 13.25f, 9.25f, 17.75f, 9.25f);
                } else if (icon == "members" || icon == "theater") {
                    g.DrawRectangle(p, 2.5f, 3.8f, 15f, 12.4f);
                    g.DrawLine(p, 12.5f, 3.8f, 12.5f, 16.2f);
                } else if (icon == "chevron-down") {
                    g.DrawLines(p, new[] { new PointF(6f, 8f), new PointF(10f, 12f), new PointF(14f, 8f) });
                } else if (icon == "plus") {
                    g.DrawLine(p, 10f, 4.5f, 10f, 15.5f);
                    g.DrawLine(p, 4.5f, 10f, 15.5f, 10f);
                } else if (icon == "close") {
                    g.DrawLine(p, 5.5f, 5.5f, 14.5f, 14.5f);
                    g.DrawLine(p, 14.5f, 5.5f, 5.5f, 14.5f);
                } else if (icon == "arrow-right") {
                    g.DrawLine(p, 4.5f, 10f, 15.5f, 10f);
                    g.DrawLines(p, new[] { new PointF(11.2f, 5.8f), new PointF(15.5f, 10f), new PointF(11.2f, 14.2f) });
                } else if (icon == "play") {
                    using (var fill = new SolidBrush(color))
                        g.FillPolygon(fill, new[] { new PointF(6.5f, 4.5f), new PointF(15.5f, 10f), new PointF(6.5f, 15.5f) });
                } else if (icon == "signal") {
                    using (var fill = new SolidBrush(color)) {
                        g.FillRectangle(fill, 4.0f, 12.5f, 3.0f, 5.0f);
                        g.FillRectangle(fill, 8.5f, 8.5f, 3.0f, 9.0f);
                        g.FillRectangle(fill, 13.0f, 4.5f, 3.0f, 13.0f);
                    }
                }
            }
            g.Restore(state);
        }
    }

    internal sealed partial class ChatForm
    {
        static readonly string[] builtIns = { "System", "Dark", "Light", "Nord" };
        readonly Button welcomeGear = ButtonFor("\uE713");
        readonly Label currentServerLabel = LabelFor("");
        readonly Panel crumbSep = new Panel { Size = Dpi.Sz(1, 14), Margin = Dpi.Pad(4, 13, 6, 13), Visible = false };
        readonly Label crumbSlash = new Label { Text = "/", AutoSize = true, UseMnemonic = false, Visible = false, Margin = Dpi.Pad(2, 0, 2, 0) };
        readonly Panel crumbRoom = new BufferedPanel { Height = Dpi.S(24), AutoSize = false, Width = Dpi.S(220), Margin = Dpi.Pad(2, 8, 4, 8), Visible = false };
        readonly ChromeButton membersToggle = new ChromeButton("Members", "members") { AccessibleName = "Toggle member roster", Visible = false };
        readonly Panel captionSep = new Panel { Size = Dpi.Sz(1, 16), Margin = Dpi.Pad(4, 12, 4, 12) };
        readonly ToolTip shellTips = new ToolTip();
        readonly PictureBox wordmark = new PictureBox();
        readonly Bitmap lightMark = ImageResource("wordmark-light-ink"), darkMark = ImageResource("wordmark");
        AppearanceSettings appearance = new AppearanceSettings();
        string SettingsPath { get { return Path.Combine(profiles, "appearance.json"); } }
        Palette palette;
        string crumbRoomName = "", crumbRoomKind = "text";

        // Cached studio typography scale matching neon.html
        Font fontTitle, fontSubTitle, fontBodyBold, fontCompact, fontCompactBold, fontSmall, fontSmallBold;
        Font fontMeta, fontMetaBold, fontMicro, fontMicroBold, fontSection, fontTag;

        void InitStudioFonts()
        {
            fontTitle = InterfaceFont.Create(10.5f, FontStyle.Bold);
            fontSubTitle = InterfaceFont.Create(10.1f, FontStyle.Bold);
            fontBodyBold = InterfaceFont.Create(9.75f, FontStyle.Bold);
            fontCompact = InterfaceFont.Create(9.4f, FontStyle.Regular);
            fontCompactBold = InterfaceFont.Create(9.4f, FontStyle.Bold);
            fontSmall = InterfaceFont.Create(9.0f, FontStyle.Regular);
            fontSmallBold = InterfaceFont.Create(9.0f, FontStyle.Bold);
            fontMeta = InterfaceFont.Create(8.6f, FontStyle.Regular);
            fontMetaBold = InterfaceFont.Create(8.6f, FontStyle.Bold);
            fontMicro = InterfaceFont.Create(8.25f, FontStyle.Regular);
            fontMicroBold = InterfaceFont.Create(8.25f, FontStyle.Bold);
            fontSection = InterfaceFont.Create(7.9f, FontStyle.Bold);
            fontTag = InterfaceFont.Create(7.1f, FontStyle.Bold);
            Disposed += (s, e) => {
                foreach (var f in new[] { fontTitle, fontSubTitle, fontBodyBold, fontCompact, fontCompactBold, fontSmall, fontSmallBold,
                    fontMeta, fontMetaBold, fontMicro, fontMicroBold, fontSection, fontTag })
                    if (f != null) f.Dispose();
            };
        }

        sealed class ChromeButton : Button
        {
            public string IconName;
            public bool Active, Danger, AccentActive, LiveIcon, DotAccent;
            public Palette CustomPalette;
            bool hot, pressed;
            public ChromeButton(string text, string icon = null)
            {
                Text = text; IconName = icon; UseMnemonic = false;
                AutoSize = false; Height = Dpi.S(26); Margin = Dpi.Pad(0, 0, 6, 0);
                FlatStyle = FlatStyle.Flat; FlatAppearance.BorderSize = 0;
                Cursor = Cursors.Hand;
                SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer, true);
            }
            public void FitWidth(Font font)
            {
                Font = font;
                int textW = Text.Length == 0 ? 0 : TextRenderer.MeasureText(Text, font, new Size(Dpi.S(400), Height), TextFormatFlags.NoPadding | TextFormatFlags.SingleLine).Width;
                int extra = (IconName != null ? Dpi.S(19) : 0) + (DotAccent ? Dpi.S(12) : 0);
                Width = Math.Max(Dpi.S(30), textW + extra + Dpi.S(18));
            }
            protected override void OnMouseEnter(EventArgs e) { base.OnMouseEnter(e); hot = true; Invalidate(); }
            protected override void OnMouseLeave(EventArgs e) { base.OnMouseLeave(e); hot = pressed = false; Invalidate(); }
            protected override void OnMouseDown(MouseEventArgs e) { base.OnMouseDown(e); pressed = e.Button == MouseButtons.Left; Invalidate(); }
            protected override void OnMouseUp(MouseEventArgs e) { base.OnMouseUp(e); pressed = false; Invalidate(); }
            protected override void OnPaint(PaintEventArgs e)
            {
                var app = FindForm() as ChatForm;
                var p = CustomPalette ?? (app == null ? null : app.palette);
                if (p == null || Width < 10 || Height < 10) { base.OnPaint(e); return; }
                var g = e.Graphics;
                var outside = Parent == null ? p.Bar : Parent.BackColor;
                g.Clear(outside);
                g.SmoothingMode = SmoothingMode.AntiAlias;

                Color fill, border, ink, iconInk;
                if (Danger) {
                    fill = Palette.Mix(outside, p.Danger, hot ? .24 : .14);
                    border = Palette.Mix(outside, p.Danger, .36);
                    ink = p.IsDark ? Color.FromArgb(255, 148, 146) : p.Danger;
                    if (hot) ink = p.IsDark ? Color.FromArgb(255, 208, 207) : p.Danger;
                    iconInk = ink;
                } else if (AccentActive && Active) {
                    fill = Palette.Mix(outside, p.Accent, hot ? .20 : .13);
                    border = Palette.Mix(outside, p.Accent, .36);
                    ink = p.Accent;
                    iconInk = p.Accent;
                } else if (Active) {
                    fill = hot ? Palette.Mix(p.Elevated, p.Text, .05) : p.Elevated;
                    border = p.StrongLine;
                    ink = p.Text;
                    iconInk = LiveIcon ? p.Voice : p.Text;
                } else {
                    fill = hot ? p.ControlHover : p.Control;
                    border = hot ? p.StrongLine : p.Line;
                    ink = hot ? p.Text : p.TextSecondary;
                    iconInk = LiveIcon ? p.Voice : ink;
                }
                if (!Enabled) {
                    fill = outside; border = p.Hairline; ink = iconInk = p.TextDim;
                } else if (pressed && hot) {
                    fill = Palette.Mix(fill, Color.Black, .15);
                }

                var rect = new Rectangle(0, 0, Width - 1, Height - 1);
                using (var path = Rounded(rect, 10))
                using (var b = new SolidBrush(fill))
                using (var pen = new Pen(border)) {
                    g.FillPath(b, path);
                    g.DrawPath(pen, path);
                }

                int x = Dpi.S(9);
                if (DotAccent) {
                    int dotSz = Dpi.S(6);
                    using (var dot = new SolidBrush(Enabled ? p.Stream : p.TextDim))
                        g.FillEllipse(dot, x, (Height - dotSz) / 2, dotSz, dotSz);
                    x += Dpi.S(11);
                }
                if (IconName != null) {
                    int iconSz = Dpi.S(14);
                    StudioIcons.Draw(g, IconName, new Rectangle(x, (Height - iconSz) / 2, iconSz, iconSz), iconInk, 1.7f);
                    x += Dpi.S(19);
                }
                if (Text.Length > 0) {
                    TextRenderer.DrawText(g, Text, Font, new Rectangle(x, 0, Math.Max(1, Width - x - Dpi.S(8)), Height), ink,
                        TextFormatFlags.VerticalCenter | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.SingleLine | TextFormatFlags.EndEllipsis);
                }
                if (Focused && ShowFocusCues)
                    ControlPaint.DrawFocusRectangle(g, Rectangle.Inflate(ClientRectangle, -3, -3), ink, fill);
            }
        }

        static Bitmap ImageResource(string name) {
            using (var stream = Assembly.GetExecutingAssembly().GetManifestResourceStream(name))
            using (var image = new Bitmap(stream)) return new Bitmap(image);
        }
        Control BuildHeader()
        {
            var header = Grid(7, 1);
            header.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            header.Tag = "bar"; header.Margin = Padding.Empty; header.Padding = Dpi.Pad(14, 0, 0, 1);
            header.Paint += (s, e) => {
                if (palette == null) return;
                using (var pen = new Pen(palette.Hairline))
                    e.Graphics.DrawLine(pen, 0, header.Height - 1, header.Width, header.Height - 1);
            };
            header.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            header.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            header.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            header.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            for (int i = 0; i < 3; i++) header.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, Dpi.S(42)));

            var logo = new PictureBox {
                Image = ImageResource("icon"), SizeMode = PictureBoxSizeMode.Zoom,
                Size = Dpi.Sz(20, 20), Anchor = AnchorStyles.Left, Margin = Dpi.Pad(0, 9, 6, 9), AccessibleName = "Noise logo"
            };
            wordmark.SizeMode = PictureBoxSizeMode.Zoom; wordmark.Size = Dpi.Sz(50, 14);
            wordmark.Anchor = AnchorStyles.Left; wordmark.Margin = Dpi.Pad(0, 12, 8, 12); wordmark.AccessibleName = "Noise";
            header.Controls.Add(logo, 0, 0); header.Controls.Add(wordmark, 1, 0);

            var crumbs = new BufferedFlowPanel {
                Dock = DockStyle.Fill, WrapContents = false, Margin = Padding.Empty, Padding = Padding.Empty, Tag = "bar"
            };
            crumbSep.Tag = "hairline";
            currentServerLabel.AutoSize = true; currentServerLabel.AutoEllipsis = true;
            currentServerLabel.MaximumSize = Dpi.Sz(220, 39);
            currentServerLabel.TextAlign = ContentAlignment.MiddleLeft;
            currentServerLabel.Margin = Dpi.Pad(4, 11, 4, 10);
            currentServerLabel.Font = fontCompactBold;
            crumbSlash.Font = fontSmall; crumbSlash.Tag = "dim"; crumbSlash.Margin = Dpi.Pad(2, 11, 3, 10);
            crumbRoom.Tag = "bar";
            crumbRoom.Paint += (s, e) => {
                if (palette == null || String.IsNullOrEmpty(crumbRoomName)) return;
                e.Graphics.Clear(palette.Bar);
                int iconSz = Dpi.S(13), textX = Dpi.S(18);
                StudioIcons.Draw(e.Graphics, crumbRoomKind == "voice" ? "speaker" : "hash",
                    new Rectangle(0, (crumbRoom.Height - iconSz) / 2, iconSz, iconSz), palette.Muted, 1.7f);
                TextRenderer.DrawText(e.Graphics, crumbRoomName, fontCompact,
                    new Rectangle(textX, 0, Math.Max(1, crumbRoom.Width - textX), crumbRoom.Height), palette.TextSecondary,
                    TextFormatFlags.VerticalCenter | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis | TextFormatFlags.SingleLine);
            };
            crumbs.Controls.Add(crumbSep);
            crumbs.Controls.Add(currentServerLabel);
            crumbs.Controls.Add(crumbSlash);
            crumbs.Controls.Add(crumbRoom);
            header.Controls.Add(crumbs, 2, 0);

            var actions = new BufferedFlowPanel { AutoSize = true, AutoSizeMode = AutoSizeMode.GrowAndShrink, Anchor = AnchorStyles.Right, WrapContents = false, Margin = Dpi.Pad(0, 6, 4, 6), Tag = "bar" };
            ConfigureGear(welcomeGear); welcomeGear.Click += (s, e) => OpenSettings("Themes");
            inviteFriend.FitWidth(fontSmall);
            membersToggle.FitWidth(fontSmall);
            membersToggle.Margin = Dpi.Pad(0, 0, 4, 0);
            membersToggle.Click += (s, e) => ToggleRoster();
            captionSep.Tag = "hairline"; captionSep.Margin = Dpi.Pad(4, 5, 4, 5);
            updateBadge = new LinkLabel {
                Text = "", AutoSize = true, Visible = false, Font = fontMicroBold,
                Margin = Dpi.Pad(0, 6, 8, 0), LinkBehavior = LinkBehavior.HoverUnderline
            };
            updateBadge.LinkClicked += (s, e) => {
                var url = updateBadge.Tag as string;
                if (!String.IsNullOrEmpty(url) && url.StartsWith("https://github.com/", StringComparison.OrdinalIgnoreCase)) {
                    try { System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo(url) { UseShellExecute = true }); } catch {}
                }
            };
            actions.Controls.Add(updateBadge);
            actions.Controls.Add(welcomeGear);
            actions.Controls.Add(inviteFriend);
            actions.Controls.Add(membersToggle);
            actions.Controls.Add(captionSep);
            header.Controls.Add(actions, 3, 0);

            AddWindowControls(header, logo, crumbs);
            Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath);
            Disposed += (s, e) => { logo.Image.Dispose(); lightMark.Dispose(); darkMark.Dispose(); shellTips.Dispose(); };
            return header;
        }
        void UpdateBreadcrumbs()
        {
            bool connected = membership != null;
            crumbSep.Visible = connected;
            membersToggle.Visible = connected;
            membersToggle.Active = rosterOpen;
            membersToggle.Invalidate();
            var active = viewingVoice ? mediaRoom : selected;
            if (!connected || active == null) {
                crumbSlash.Visible = crumbRoom.Visible = false;
                crumbRoomName = "";
                return;
            }
            crumbRoomKind = active.kind == "voice" ? "voice" : "text";
            string text = active.name;
            if (viewingVoice && focusStream && player != null && watchedSources.Length > 0) {
                string who = WatchingOwnersLabel();
                if (!String.IsNullOrEmpty(who)) text = active.name + " · " + who;
            }
            crumbRoomName = text;
            int needed = TextRenderer.MeasureText(text, fontCompact, Dpi.Sz(340, 24), TextFormatFlags.NoPadding | TextFormatFlags.SingleLine).Width + Dpi.S(24);
            crumbRoom.Width = Math.Min(Dpi.S(340), Math.Max(Dpi.S(60), needed));
            crumbSlash.Visible = crumbRoom.Visible = true;
            crumbRoom.Invalidate();
        }
        void ConfigureGear(Button gear)
        {
            gear.AccessibleName = "Settings"; gear.Tag = "quiet"; gear.Font = new Font("Segoe MDL2 Assets", 11.5f);
            gear.AutoSize = false; gear.Size = Dpi.Sz(26, 26); gear.Padding = Padding.Empty;
            gear.Anchor = AnchorStyles.Right; gear.Margin = Dpi.Pad(0, 0, 2, 0);
            shellTips.SetToolTip(gear, "Settings");
        }
        void LoadAppearance()
        {
            try {
                if (File.Exists(SettingsPath) && new FileInfo(SettingsPath).Length <= 65536) {
                    var saved = new JavaScriptSerializer().Deserialize<AppearanceSettings>(File.ReadAllText(SettingsPath));
                    if (saved != null && saved.Themes != null) {
                        appearance = saved;
                        appearance.Themes.RemoveAll(t => t == null || !t.Valid() || builtIns.Contains(t.Name));
                    }
                }
            }
            catch (IOException) {} catch (UnauthorizedAccessException) {} catch (ArgumentException) {} catch (InvalidOperationException) {}
            ApplyTheme(appearance.Selected, false);
            Activated += (s, e) => { if (appearance.Selected == "System") ApplyTheme("System", false); };
        }
        void ApplyTheme(string name, bool save)
        {
            var custom = appearance.Themes.FirstOrDefault(t => t.Name == name);
            if (custom == null && !builtIns.Contains(name)) name = "System";
            appearance.Selected = name;
            palette = Palette.For(name, custom);
            ThemeSizingFrame();
            PaintControls(this, palette.Canvas);
            wordmark.Image = Palette.Ink(palette.Bar) == Color.White ? lightMark : darkMark;
            welcomeMark.Image = wordmark.Image;
            RefreshWorkspaceColors();
            if (!save) return;
            try {
                Directory.CreateDirectory(profiles);
                using (var stream = new FileStream(SettingsPath, FileMode.Create, FileAccess.Write, FileShare.Read))
                using (var writer = new StreamWriter(stream)) writer.Write(new JavaScriptSerializer().Serialize(appearance));
            }
            catch (IOException) { status.Text = "Appearance changed for this session. Could not save it."; }
            catch (UnauthorizedAccessException) { status.Text = "Appearance changed for this session. Could not save it."; }
        }
        void PaintControls(Control c, Color background)
        {
            string role = c.Tag as string;
            if (role == "rail" || role == "sidebar") background = palette.Rail;
            else if (role == "server-rail") background = palette.ServerRail;
            else if (role == "roster") background = palette.Roster;
            else if (role == "dock") background = palette.Dock;
            else if (role == "self-strip") background = palette.SelfStrip;
            else if (role == "line") background = palette.Line;
            else if (role == "hairline") background = palette.Hairline;
            else if (role == "bar") background = palette.Bar;
            else if (role == "stage" || role == "subbar") background = palette.Canvas;
            else if (role == "stream-hero") background = palette.IsDark ? Color.FromArgb(11, 13, 17) : palette.Bar;
            else if (role == "stream-bar") background = palette.IsDark ? Color.FromArgb(15, 17, 23) : palette.Dock;
            else if (role == "segmented") background = Palette.Mix(palette.Canvas, palette.Text, .035);
            if (c is SplitterPanel) background = palette.Canvas;
            if (c is Button && !(c is ChromeButton) && !(c is VoiceIconButton) && !(c is VoiceDockRoomButton) && !(c is SegmentedTabButton)) {
                var b = (Button)c; b.FlatStyle = FlatStyle.Flat; b.FlatAppearance.BorderSize = 1;
                b.FlatAppearance.BorderColor = palette.Line; background = b == send ? palette.Accent : palette.Control;
            }
            if (c is TextBox || c is ComboBox) background = palette.Field;
            if (role == "quiet" || role == "link") {
                var button = (Button)c;
                button.FlatAppearance.BorderSize = 0;
                background = button.Parent == null ? background : button.Parent.BackColor;
            }
            if (role == "window-ctrl" && c is Button) {
                var button = (Button)c;
                button.FlatAppearance.BorderSize = 0;
                button.FlatAppearance.MouseOverBackColor = button.AccessibleName == "Close" ? Color.FromArgb(196, 43, 28) : palette.ControlHover;
                background = palette.Bar;
            }
            if (role == "server" || role == "active-server" || role == "add-server")
                background = role == "active-server" ? palette.Accent : role == "add-server" ? palette.ServerRail : palette.Tile;
            if (role == "primary") background = palette.Accent;
            if (role == "card") background = palette.Tile;
            if (role == "media-selected") ((Button)c).FlatAppearance.BorderColor = palette.Link;
            if (role == "media-tab") background = palette.Canvas;
            if (role == "current-page") { ((Button)c).FlatAppearance.BorderSize = 0; background = palette.Elevated; }
            if (role == "switch" && c is Button) {
                var b = (Button)c; b.FlatAppearance.BorderSize = 0;
                b.FlatAppearance.MouseOverBackColor = palette.Elevated; background = palette.Rail;
            }
            if (c is ComboBox) ((ComboBox)c).FlatStyle = FlatStyle.Flat;
            if (c is ThemedChoice) {
                var tc = (ThemedChoice)c;
                tc.Colors = palette;
                if (tc.IsHandleCreated) ThemeListWindow(tc, palette);
            }
            if (c is ThemedCheck) ((ThemedCheck)c).Colors = palette;
            if (c is GainSlider) ((GainSlider)c).Colors = palette;
            if (c is ChromeButton) ((ChromeButton)c).CustomPalette = palette;
            if (c is EntryButton) ((EntryButton)c).CustomPalette = palette;
            if (c is EntryField) { ((EntryField)c).Colors = palette; background = palette.Field; }
            c.BackColor = background;
            c.ForeColor = c == send || role == "primary" || role == "active-server" ? palette.BrandInk
                : role == "link" ? palette.Link
                : role == "dim" ? palette.TextDim
                : role == "secondary" ? palette.TextSecondary
                : c == status || c == roomCount || role == "muted" || role == "quiet" || role == "add-server" ? palette.Muted
                : role == "window-ctrl" ? palette.TextSecondary
                : palette.Text;
            if (role == "danger") c.ForeColor = palette.Danger;
            foreach (Control child in c.Controls) PaintControls(child, background);
        }
        void EditTheme(CustomTheme custom, IWin32Window owner = null)
        {
            using (var editor = new Form { Text = custom == null ? "Create a theme" : "Edit theme", StartPosition = FormStartPosition.CenterParent,
                    AutoScaleMode = AutoScaleMode.None, FormBorderStyle = FormBorderStyle.None, ShowInTaskbar = false, ClientSize = Dpi.Sz(440, 335), Font = Font }) {
                var layout = Grid(2, 6); layout.Padding = Dpi.Pad(18);
                editor.HandleCreated += (s, e) => ApplyDwmSurface(editor, palette, false);
                layout.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize)); layout.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
                var titleBar = WorkspaceLabel(editor.Text, true); layout.Controls.Add(titleBar, 0, 0); layout.SetColumnSpan(titleBar, 2);
                var name = new TextBox { Text = custom == null ? "" : custom.Name, MaxLength = 40, Dock = DockStyle.Fill, AccessibleName = "Theme name" };
                layout.Controls.Add(LabelFor("Name"), 0, 1); layout.Controls.Add(name, 1, 1);
                var presets = new FlowLayoutPanel { AutoSize = true, Dock = DockStyle.Fill, Margin = Padding.Empty };
                layout.Controls.Add(LabelFor("Starting palette"), 0, 2); layout.Controls.Add(presets, 1, 2);
                var canvas = ColorButton(layout, 3, "Canvas", custom == null ? "#201c1e" : custom.Canvas);
                var accent = ColorButton(layout, 4, "Accent", custom == null ? "#ffb562" : custom.Accent);
                var actions = new FlowLayoutPanel { AutoSize = true, Dock = DockStyle.Fill, FlowDirection = FlowDirection.RightToLeft };
                var save = ButtonFor(custom == null ? "Create theme" : "Save theme"); save.Tag = "primary";
                var cancel = ButtonFor("Cancel"); cancel.DialogResult = DialogResult.Cancel; editor.CancelButton = cancel;
                actions.Controls.Add(save); actions.Controls.Add(cancel);
                if (custom != null) {
                    var remove = ButtonFor("Delete"); remove.Tag = "danger"; actions.Controls.Add(remove);
                    remove.Click += (s, e) => {
                        if (MessageBox.Show(editor, "Delete this saved theme?", editor.Text, MessageBoxButtons.YesNo, MessageBoxIcon.Question) != DialogResult.Yes) return;
                        appearance.Themes.Remove(custom); ApplyTheme("System", true); editor.DialogResult = DialogResult.OK;
                    };
                }
                layout.Controls.Add(actions, 0, 5); layout.SetColumnSpan(actions, 2);
                editor.Controls.Add(layout); editor.AcceptButton = save;
                Action preview = () => {
                    var draft = Palette.For("", new CustomTheme { Canvas = canvas.Text, Accent = accent.Text });
                    var applied = palette;
                    try { palette = draft; PaintControls(editor, draft.Canvas); } finally { palette = applied; }
                    foreach (var swatch in new[] { canvas, accent }) {
                        swatch.BackColor = ColorTranslator.FromHtml(swatch.Text); swatch.ForeColor = Palette.Ink(swatch.BackColor);
                    }
                };
                foreach (var preset in new[] { new[] { "Ember", "#201c1e", "#ffb562" }, new[] { "Lagoon", "#14282c", "#73e0c3" }, new[] { "Parchment", "#f4ecde", "#a24234" } }) {
                    var pick = ButtonFor(preset[0]); presets.Controls.Add(pick);
                    pick.Click += (s, e) => { canvas.Text = preset[1]; accent.Text = preset[2]; };
                }
                canvas.TextChanged += (s, e) => preview(); accent.TextChanged += (s, e) => preview();
                save.Click += (s, e) => {
                    string title = name.Text.Trim();
                    if (title.Length == 0 || builtIns.Concat(appearance.Themes.Where(t => t != custom).Select(t => t.Name)).Contains(title, StringComparer.OrdinalIgnoreCase)) {
                        MessageBox.Show(editor, "Enter a unique theme name.", "Theme name"); name.Focus(); return;
                    }
                    var next = custom ?? new CustomTheme();
                    next.Name = title; next.Canvas = canvas.Text; next.Accent = accent.Text;
                    if (custom == null) appearance.Themes.Add(next);
                    ApplyTheme(title, true); editor.DialogResult = DialogResult.OK;
                };
                preview(); editor.Shown += (s, e) => name.Focus();
                editor.ShowDialog(owner ?? this);
            }
        }
        static Button ColorButton(TableLayoutPanel layout, int row, string label, string hex)
        {
            var b = ButtonFor(hex); b.FlatStyle = FlatStyle.Flat; b.BackColor = ColorTranslator.FromHtml(hex);
            b.ForeColor = Palette.Ink(b.BackColor); b.AccessibleName = label + " color";
            b.Click += (s, e) => {
                using (var picker = new ColorDialog { Color = b.BackColor, FullOpen = true })
                    if (picker.ShowDialog(b.FindForm()) == DialogResult.OK) {
                        b.BackColor = picker.Color; b.ForeColor = Palette.Ink(picker.Color);
                        b.Text = String.Format("#{0:X2}{1:X2}{2:X2}", picker.Color.R, picker.Color.G, picker.Color.B);
                    }
            };
            layout.Controls.Add(LabelFor(label), 0, row); layout.Controls.Add(b, 1, row);
            return b;
        }
    }
}
