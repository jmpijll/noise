using System;
using System.Collections.Generic;
using System.Drawing;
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
        public Palette(string canvas, string rail, string bar, string field, string raised, string text, string muted, string accent)
        {
            Canvas = Hex(canvas); Rail = Hex(rail); Bar = Hex(bar); Field = Hex(field);
            Raised = Hex(raised); Text = Hex(text); Muted = Hex(muted); Accent = Hex(accent); Link = Accent;
            Line = Mix(Canvas, Text, .14);
        }
        static Color Hex(string hex) { return ColorTranslator.FromHtml(hex); }
        static Color Mix(Color a, Color b, double amount) {
            return Color.FromArgb((int)(a.R + (b.R-a.R)*amount), (int)(a.G + (b.G-a.G)*amount), (int)(a.B + (b.B-a.B)*amount));
        }
        static double Linear(byte v) { return v <= 10 ? v / 3294.6 : Math.Pow((v/255.0 + .055) / 1.055, 2.4); }
        public static Color Ink(Color c) {
            double luminance = .2126 * Linear(c.R) + .7152 * Linear(c.G) + .0722 * Linear(c.B);
            return 1.05 / (luminance + .05) >= (luminance + .05) / .05 ? Color.White : Color.Black;
        }
        public static Palette For(string name, CustomTheme custom)
        {
            if (custom != null) {
                var p = new Palette(custom.Canvas,custom.Canvas,custom.Canvas,custom.Canvas,custom.Canvas,"#ffffff","#ffffff",custom.Accent);
                p.Text = Ink(p.Canvas); p.Muted = p.Text;
                var depth = p.Text == Color.White ? Color.Black : Color.White;
                p.Bar = Mix(p.Canvas, depth, .25); p.Rail = Mix(p.Canvas, depth, .13);
                p.Raised = Mix(p.Canvas, depth, .17); p.Field = p.Canvas; p.Line = Mix(p.Canvas, p.Text, .23);
                return p;
            }
            if (name == "System") {
                var light = Registry.GetValue(@"HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "AppsUseLightTheme", 1);
                name = Object.Equals(light, 0) ? "Dark" : "Light";
            }
            if (name == "Light") return new Palette("#fdfcfb","#f6f5f3","#f1f0ee","#ffffff","#eeece9","#212326","#555b61","#97500d") { Link = Hex("#854911") };
            if (name == "Nord") return new Palette("#2e3440","#323946","#2b303b","#363d4b","#3b4252","#eceff4","#d8dee9","#88c0d0");
            return new Palette("#17181b","#141518","#101113","#1c1d21","#212327","#eeeff1","#a4a6ad","#eab474") { Link = Hex("#f0b470") };
        }
    }

    internal sealed partial class ChatForm
    {
        static readonly string[] builtIns = {"System","Dark","Light","Nord"};
        readonly Button appearanceButton = ButtonFor("Themes");
        readonly ContextMenuStrip appearanceMenu = new ContextMenuStrip();
        readonly PictureBox wordmark = new PictureBox();
        readonly Bitmap lightMark = ImageResource("wordmark-light-ink"), darkMark = ImageResource("wordmark");
        AppearanceSettings appearance = new AppearanceSettings();
        string SettingsPath { get { return Path.Combine(profiles, "appearance.json"); } }
        Palette palette;

        static Bitmap ImageResource(string name) {
            using (var stream = Assembly.GetExecutingAssembly().GetManifestResourceStream(name))
            using (var image = new Bitmap(stream)) return new Bitmap(image);
        }
        Control BuildHeader()
        {
            var header = Grid(9, 1);
            header.Tag = "bar"; header.Margin = Padding.Empty; header.Padding = new Padding(12, 0, 0, 0);
            header.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            header.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            header.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            header.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            header.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            header.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            for (int i = 0; i < 3; i++) header.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 44));
            var logo = new PictureBox { Image = ImageResource("icon"), SizeMode = PictureBoxSizeMode.Zoom,
                Size = new Size(27,27), Anchor = AnchorStyles.Left, AccessibleName = "Noise logo" };
            wordmark.SizeMode = PictureBoxSizeMode.Zoom; wordmark.Size = new Size(70,20);
            wordmark.Anchor = AnchorStyles.Left; wordmark.AccessibleName = "Noise";
            appearanceButton.Tag = "quiet";
            header.Controls.Add(logo,0,0); header.Controls.Add(wordmark,1,0);
            serverButton.Anchor = AnchorStyles.Left;
            serverButton.Tag = "quiet";
            serverButton.MaximumSize = new Size(230,0); serverButton.AutoEllipsis = true;
            serverButton.Click += (s,e) => ShowServers();
            header.Controls.Add(serverButton,2,0);
            header.Controls.Add(inviteFriend,3,0); header.Controls.Add(appearanceButton,4,0); header.Controls.Add(disconnect,5,0);
            AddWindowControls(header,logo);
            disconnect.Visible = false;
            appearanceButton.Click += (s,e) => { BuildThemeMenu(); appearanceMenu.Show(appearanceButton, 0, appearanceButton.Height); };
            Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath);
            FormClosed += (s,e) => { logo.Image.Dispose(); lightMark.Dispose(); darkMark.Dispose(); appearanceMenu.Dispose(); };
            return header;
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
            Activated += (s,e) => { if (appearance.Selected == "System") ApplyTheme("System", false); };
        }
        void ApplyTheme(string name, bool save)
        {
            var custom = appearance.Themes.FirstOrDefault(t => t.Name == name);
            if (custom == null && !builtIns.Contains(name)) name = "System";
            appearance.Selected = name;
            palette = Palette.For(name, custom);
            PaintControls(this, palette.Canvas);
            wordmark.Image = Palette.Ink(palette.Bar) == Color.White ? lightMark : darkMark;
            welcomeMark.Image = wordmark.Image;
            appearanceButton.Text = "Themes";
            appearanceButton.AccessibleName = "Themes, current selection: " + name;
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
            if (c.Tag as string == "rail") background = palette.Rail;
            if (c.Tag as string == "line") background = palette.Line;
            if (c.Tag as string == "bar") background = palette.Bar;
            if (c is SplitterPanel) background = palette.Canvas;
            if (c is Button) {
                var b = (Button)c; b.FlatStyle = FlatStyle.Flat; b.FlatAppearance.BorderSize = 1;
                b.FlatAppearance.BorderColor = palette.Line; background = b == send ? palette.Accent : palette.Raised;
            }
            if (c is TextBox || c is ComboBox) background = palette.Field;
            string role = c.Tag as string;
            if (role == "quiet" || role == "link") {
                var button = (Button)c;
                button.FlatAppearance.BorderSize = 0;
                background = button.Parent.BackColor;
            }
            if (role == "primary") background = palette.Accent;
            if (role == "card") background = palette.Raised;
            if (role == "switch" && c is Button) {
                var b = (Button)c; b.FlatAppearance.BorderSize = 0;
                b.FlatAppearance.MouseOverBackColor = palette.Raised; background = palette.Rail;
            }
            if (c is ComboBox) ((ComboBox)c).FlatStyle = FlatStyle.Flat;
            if (c is EntryField) background = palette.Field;
            c.BackColor = background;
            c.ForeColor = c == send || role == "primary" ? Palette.Ink(palette.Accent) : role == "link" ? palette.Link : c == status || c == roomCount || role == "muted" || role == "quiet" ? palette.Muted : palette.Text;
            foreach (Control child in c.Controls) PaintControls(child, background);
        }
        void BuildThemeMenu()
        {
            while (appearanceMenu.Items.Count > 0) appearanceMenu.Items[0].Dispose();
            foreach (string key in builtIns.Concat(appearance.Themes.Select(t => t.Name))) {
                string themeName = key;
                var item = new ToolStripMenuItem(key.Replace("&","&&")) { Checked = appearance.Selected == key };
                item.Click += (s,e) => ApplyTheme(themeName, true); appearanceMenu.Items.Add(item);
            }
            appearanceMenu.Items.Add(new ToolStripSeparator());
            appearanceMenu.Items.Add("New custom theme...", null, (s,e) => EditTheme(null));
            var custom = appearance.Themes.FirstOrDefault(t => t.Name == appearance.Selected);
            if (custom != null) appearanceMenu.Items.Add("Edit custom theme...", null, (s,e) => EditTheme(custom));
            if (membership != null) {
                appearanceMenu.Items.Add(new ToolStripSeparator());
                appearanceMenu.Items.Add("Equal pane widths", null, (s,e) => LayoutPanes(true));
                appearanceMenu.Items.Add("Reset pane widths", null, (s,e) => LayoutPanes(false));
            }
        }
        void EditTheme(CustomTheme custom, IWin32Window owner = null)
        {
            using (var editor = new Form { Text = custom == null ? "Create a theme" : "Edit theme", StartPosition = FormStartPosition.CenterParent,
                    FormBorderStyle = FormBorderStyle.FixedDialog, MaximizeBox = false, MinimizeBox = false,
                    ShowInTaskbar = false, ClientSize = new Size(375,210), Font = Font }) {
                var layout = Grid(2, 4); layout.Padding = new Padding(14);
                layout.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize)); layout.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,100));
                var name = new TextBox { Text = custom == null ? "" : custom.Name, MaxLength = 40, Dock = DockStyle.Fill, AccessibleName = "Theme name" };
                layout.Controls.Add(LabelFor("Theme name"),0,0); layout.Controls.Add(name,1,0);
                var canvas = ColorButton(layout,1,"Background",custom == null ? "#201c1e" : custom.Canvas);
                var accent = ColorButton(layout,2,"Accent",custom == null ? "#ffb562" : custom.Accent);
                var save = ButtonFor("Save theme"); layout.Controls.Add(save,1,3);
                editor.Controls.Add(layout); editor.AcceptButton = save;
                save.Click += (s,e) => {
                    string title = name.Text.Trim();
                    if (title.Length == 0 || builtIns.Concat(appearance.Themes.Where(t => t != custom).Select(t => t.Name)).Contains(title, StringComparer.OrdinalIgnoreCase)) {
                        MessageBox.Show(editor,"Enter a unique theme name.","Theme name"); name.Focus(); return;
                    }
                    var next = custom ?? new CustomTheme();
                    next.Name = title; next.Canvas = canvas.Text; next.Accent = accent.Text;
                    if (custom == null) appearance.Themes.Add(next);
                    ApplyTheme(title,true); editor.DialogResult = DialogResult.OK;
                };
                PaintControls(editor,palette.Canvas);
                foreach(var swatch in new[]{canvas,accent}) { swatch.BackColor=ColorTranslator.FromHtml(swatch.Text); swatch.ForeColor=Palette.Ink(swatch.BackColor); }
                editor.ShowDialog(owner ?? this);
            }
        }
        static Button ColorButton(TableLayoutPanel layout, int row, string label, string hex)
        {
            var b = ButtonFor(hex); b.FlatStyle = FlatStyle.Flat; b.BackColor = ColorTranslator.FromHtml(hex);
            b.ForeColor = Palette.Ink(b.BackColor); b.AccessibleName = label + " color";
            b.Click += (s,e) => {
                using (var picker = new ColorDialog { Color = b.BackColor, FullOpen = true })
                    if (picker.ShowDialog(b.FindForm()) == DialogResult.OK) {
                        b.BackColor = picker.Color; b.ForeColor = Palette.Ink(picker.Color);
                        b.Text = String.Format("#{0:X2}{1:X2}{2:X2}", picker.Color.R, picker.Color.G, picker.Color.B);
                    }
            };
            layout.Controls.Add(LabelFor(label),0,row); layout.Controls.Add(b,1,row);
            return b;
        }
    }
}
