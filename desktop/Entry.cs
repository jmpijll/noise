using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.IO;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm
    {
        enum EntryMode { Invite, Saved, Account }
        readonly TableLayoutPanel welcome = Stack();
        readonly PictureBox welcomeMark = new PictureBox();
        readonly Label entryTitle = LabelFor(""), entryNote = LabelFor(""), entryStatus = LabelFor("");
        readonly Dictionary<EntryMode, TableLayoutPanel> entryPages = new Dictionary<EntryMode, TableLayoutPanel>();
        readonly Dictionary<EntryMode, Button> entryActions = new Dictionary<EntryMode, Button>();
        readonly Dictionary<EntryMode, Button> entryLinks = new Dictionary<EntryMode, Button>();

        static TableLayoutPanel Stack()
        {
            var grid = Grid(1, 0);
            grid.AutoSize = true; grid.AutoSizeMode = AutoSizeMode.GrowAndShrink;
            grid.Margin = Padding.Empty; grid.Dock = DockStyle.Top;
            grid.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,100));
            return grid;
        }
        static void Append(TableLayoutPanel grid, Control control)
        {
            int row = grid.RowCount++;
            grid.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            grid.Controls.Add(control, 0, row);
        }
        void BuildEntry()
        {
            var center = Grid(1,1);
            center.Dock = DockStyle.Top; center.Margin = Padding.Empty;
            center.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,100));
            center.RowStyles.Add(new RowStyle(SizeType.Percent,100));
            welcome.Dock = DockStyle.None; welcome.Anchor = AnchorStyles.None;
            welcome.MinimumSize = Dpi.Sz(340, 0); welcome.MaximumSize = Dpi.Sz(340, 0);
            center.Controls.Add(welcome); entry.Controls.Add(center);
            Action fit = () => center.Height = Math.Max(entry.ClientSize.Height, welcome.Height + Font.Height * 2);
            entry.SizeChanged += (s,e) => fit(); welcome.SizeChanged += (s,e) => fit();

            var brand = new BufferedFlowPanel { AutoSize = true, WrapContents = false, Margin = Dpi.Pad(0, 0, 0, 20) };
            var mark = new PictureBox { Size = Dpi.Sz(36, 36), SizeMode = PictureBoxSizeMode.Zoom,
                Image = ImageResource("icon"), Margin = Dpi.Pad(0, 0, 7, 0) };
            welcomeMark.Size = Dpi.Sz(102, 36); welcomeMark.Margin = Padding.Empty;
            welcomeMark.SizeMode = PictureBoxSizeMode.Zoom; welcomeMark.AccessibleName = "Noise";
            brand.Controls.Add(mark); brand.Controls.Add(welcomeMark); Append(welcome,brand);
            Disposed += (s,e) => mark.Image.Dispose();
            entryTitle.Font = new Font(Font.FontFamily, 19.5f, FontStyle.Bold);
            entryTitle.Margin = Dpi.Pad(0, 0, 0, 10); Append(welcome,entryTitle);
            entryNote.Tag = "muted"; entryNote.Margin = Dpi.Pad(0, 0, 0, 14); Append(welcome,entryNote);

            var join = EntryPage(EntryMode.Invite);
            invite.UseSystemPasswordChar = true;
            EntryInput(join, "Native invite link", invite, false);
            EntryInput(join, "Display name", display, false);
            EntryAction(join, EntryMode.Invite, "Join host", JoinHost);

            var saved = EntryPage(EntryMode.Saved);
            EntryInput(saved, "Membership file", memberFile, true);
            EntryAction(saved, EntryMode.Saved, "Connect", () => OpenMember(memberFile.Text));

            var account = EntryPage(EntryMode.Account);
            password.UseSystemPasswordChar = true;
            EntryInput(account, "Membership file for this host", knownFile, true);
            EntryInput(account, "Username", username, false);
            EntryInput(account, "Password", password, false);
            EntryAction(account, EntryMode.Account, "Sign in", SignInAccount);

            EntryLink(EntryMode.Invite, "Join with an invite");
            EntryLink(EntryMode.Saved, "Use a saved membership");
            EntryLink(EntryMode.Account, "Sign in with an account");
            var host = ButtonFor("Host a server"); host.Tag = "link"; host.Anchor = AnchorStyles.None;
            host.Margin = Padding.Empty; host.Click += (s,e) => ShowLocalHost();
            Append(welcome,host);
            entryStatus.MaximumSize = Dpi.Sz(340, 0); entryStatus.Tag = "muted";
            entryStatus.Margin = Dpi.Pad(0, 8, 0, 0); Append(welcome,entryStatus);
            status.TextChanged += (s,e) => {
                if (membership == null) { entryStatus.Text = status.Text; entryStatus.Visible = status.Text.Length > 0; }
                status.Visible = membership != null && status.Text.Length > 0;
            };
        }
        TableLayoutPanel EntryPage(EntryMode mode)
        {
            var page = Stack(); entryPages.Add(mode,page); Append(welcome,page); return page;
        }
        void EntryInput(TableLayoutPanel page, string caption, TextBox field, bool browse)
        {
            var label = WorkspaceLabel(caption,false);
            label.Margin = Dpi.Pad(0, 0, 0, 5); Append(page,label);
            field.AccessibleName = caption; field.BorderStyle = BorderStyle.None;
            field.Anchor = AnchorStyles.Left | AnchorStyles.Right; field.Margin = Padding.Empty;
            var shell = new EntryField { Dock = DockStyle.Top, Height = Dpi.S(40), Padding = Dpi.Pad(11, 2, 8, 2),
                Margin = Dpi.Pad(0, 0, 0, 14), ColumnCount = browse ? 2 : 1, RowCount = 1 };
            shell.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,100));
            shell.RowStyles.Add(new RowStyle(SizeType.Percent,100));
            shell.Controls.Add(field,0,0);
            if (browse) {
                shell.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
                var button = ButtonFor("Browse…"); button.Tag = "link"; button.Margin = Padding.Empty;
                button.Padding = Padding.Empty; button.AccessibleName = "Browse for " + caption.ToLowerInvariant();
                button.Click += (s,e) => {
                    using (var dlg = new OpenFileDialog { Filter = "Noise membership (*.json)|*.json|All files (*.*)|*.*",
                        InitialDirectory = Directory.Exists(profiles) ? profiles : null })
                        if (dlg.ShowDialog(this) == DialogResult.OK) field.Text = dlg.FileName;
                };
                shell.Controls.Add(button,1,0);
            }
            shell.Click += (s,e) => field.Focus();
            shell.Enter += (s,e) => shell.Invalidate(); shell.Leave += (s,e) => shell.Invalidate();
            Append(page,shell);
        }
        void EntryAction(TableLayoutPanel page, EntryMode mode, string text, Func<Task> action)
        {
            var button = new EntryButton { Text = text, Tag = "primary", Height = Dpi.S(40), Dock = DockStyle.Top,
                Font = new Font(Font,FontStyle.Bold), Margin = Dpi.Pad(0, 0, 0, 8) };
            button.Click += async (s,e) => await Act(action);
            entryActions.Add(mode,button); Append(page,button);
        }
        void EntryLink(EntryMode mode, string text)
        {
            var button = ButtonFor(text); button.Tag = "link"; button.Anchor = AnchorStyles.None;
            button.Padding = Dpi.Pad(5,1,5,1); button.Margin = Padding.Empty;
            button.Click += (s,e) => ShowEntry(mode,true);
            entryLinks.Add(mode,button); Append(welcome,button);
        }
        void ShowEntry(EntryMode mode, bool focus)
        {
            welcome.SuspendLayout();
            foreach (var item in entryPages) item.Value.Visible = item.Key == mode;
            foreach (var item in entryLinks) item.Value.Visible = item.Key != mode;
            entryTitle.Text = mode == EntryMode.Invite ? "Join Noise" : mode == EntryMode.Saved ? "Welcome back" : "Sign in to Noise";
            entryNote.Text = mode == EntryMode.Invite ? "Use the native invite your host shared with you."
                : mode == EntryMode.Saved ? "Connect with your saved membership." : "Use your account on this host.";
            status.Visible = false; status.Text = ""; entryStatus.Visible = false;
            AcceptButton = entryActions[mode];
            welcome.ResumeLayout(true);
            if (focus) (mode == EntryMode.Invite ? invite : mode == EntryMode.Saved ? memberFile : knownFile).Focus();
        }

        static GraphicsPath Rounded(Rectangle bounds, int diameter)
        {
            var path = new GraphicsPath();
            path.AddArc(bounds.Left,bounds.Top,diameter,diameter,180,90);
            path.AddArc(bounds.Right-diameter,bounds.Top,diameter,diameter,270,90);
            path.AddArc(bounds.Right-diameter,bounds.Bottom-diameter,diameter,diameter,0,90);
            path.AddArc(bounds.Left,bounds.Bottom-diameter,diameter,diameter,90,90);
            path.CloseFigure(); return path;
        }
        static void RoundSurface(Form surface,int radius) {
            bool dwmRounded = false;
            Action resize=()=>{
                if (dwmRounded) return;
                if(surface.IsHandleCreated && ApplyDwmSurface(surface, null, radius <= 8)) {
                    dwmRounded = true;
                    return;
                }
                if(surface.Width<=radius*2 || surface.Height<=radius*2)return;
                using(var path=Rounded(new Rectangle(0,0,surface.Width,surface.Height),radius*2)){
                    var old=surface.Region;surface.Region=new Region(path);if(old!=null)old.Dispose();
                }
            };
            surface.HandleCreated+=(s,e)=>{
                if(ApplyDwmSurface(surface, null, radius <= 8)) dwmRounded = true;
                else resize();
            };
            surface.SizeChanged+=(s,e)=>resize();
            if(surface.IsHandleCreated) resize();
        }
        sealed class GainSlider : TrackBar
        {
            public Palette Colors;
            public GainSlider(){
                AutoSize=false;Height=Dpi.S(24);Dock=DockStyle.Top;TickStyle=TickStyle.None;
                SetStyle(ControlStyles.UserPaint|ControlStyles.OptimizedDoubleBuffer,true);
            }
            protected override void OnPaint(PaintEventArgs e){
                if(Colors==null || Width<20){base.OnPaint(e);return;}
                var g=e.Graphics;var bg=Parent==null ? BackColor : Parent.BackColor;
                g.Clear(bg);g.SmoothingMode=SmoothingMode.AntiAlias;
                int pad=Dpi.S(9), r=Dpi.S(6);
                int y=Height/2, x=pad+(Width-pad*2)*(Value-Minimum)/Math.Max(1,Maximum-Minimum);
                using(var line=new Pen(Palette.Mix(bg,Colors.Text,.14),Dpi.Sf(4)){StartCap=LineCap.Round,EndCap=LineCap.Round})g.DrawLine(line,pad,y,Width-pad,y);
                var ink=Enabled?Colors.Link:Colors.Muted;
                using(var line=new Pen(ink,Dpi.Sf(4)){StartCap=LineCap.Round,EndCap=LineCap.Round})g.DrawLine(line,pad,y,Math.Max(pad,x),y);
                using(var thumb=new SolidBrush(ink))g.FillEllipse(thumb,x-r,y-r,r*2,r*2);
                using(var ring=new Pen(bg,Dpi.Sf(1.5f)))g.DrawEllipse(ring,x-r,y-r,r*2,r*2);
                if(Focused && ShowFocusCues)ControlPaint.DrawFocusRectangle(g,Rectangle.Inflate(ClientRectangle,-1,-1),ForeColor,BackColor);
            }
        }
        sealed class PlaceholderTextBox : TextBox
        {
            public string Placeholder = "";
            public Palette Colors;
            protected override void WndProc(ref System.Windows.Forms.Message m)
            {
                base.WndProc(ref m);
                const int WM_PAINT = 0x0F;
                if (m.Msg == WM_PAINT && TextLength == 0 && !String.IsNullOrEmpty(Placeholder) && Colors != null) {
                    using (var g = Graphics.FromHwnd(Handle)) {
                        var rect = new Rectangle(1, 0, Math.Max(1, ClientSize.Width - 2), ClientSize.Height);
                        TextRenderer.DrawText(g, Placeholder, Font, rect, Colors.Muted,
                            TextFormatFlags.VerticalCenter | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.SingleLine | TextFormatFlags.EndEllipsis);
                    }
                }
            }
        }
        sealed class EntryField : TableLayoutPanel
        {
            public Palette Colors;
            protected override void OnPaintBackground(PaintEventArgs e)
            {
                if (Width < 16 || Height < 16) { base.OnPaintBackground(e); return; }
                e.Graphics.Clear(Parent.BackColor); e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
                var border = Colors == null ? ForeColor : ContainsFocus ? Palette.Mix(BackColor, Colors.Link, .55) : Colors.Line;
                using (var path = Rounded(new Rectangle(0, 0, Width - 1, Height - 1), 14))
                using (var fill = new SolidBrush(BackColor))
                using (var line = new Pen(border, 1f)) {
                    e.Graphics.FillPath(fill, path); e.Graphics.DrawPath(line, path);
                }
            }
        }
        sealed class ThemedChoice : ComboBox
        {
            public Palette Colors;
            public ThemedChoice()
            {
                DropDownStyle=ComboBoxStyle.DropDownList;DrawMode=DrawMode.OwnerDrawFixed;ItemHeight=Dpi.S(30);
                MaxDropDownItems=8;
                SetStyle(ControlStyles.UserPaint|ControlStyles.AllPaintingInWmPaint|ControlStyles.OptimizedDoubleBuffer,true);
            }
            int committedIndex;
            bool FinishBrowse(Keys key)
            {
                if ((key!=Keys.Escape && key!=Keys.Enter) || !DroppedDown) return false;
                int result=key==Keys.Escape ? committedIndex : SelectedIndex;
                DroppedDown=false;
                if (result>=-1 && result<Items.Count) SelectedIndex=result;
                Invalidate();
                if(key==Keys.Enter)OnSelectionChangeCommitted(EventArgs.Empty);
                return true;
            }
            protected override bool ProcessCmdKey(ref System.Windows.Forms.Message msg, Keys keyData)
            {
                if(FinishBrowse(keyData))return true;
                return base.ProcessCmdKey(ref msg,keyData);
            }
            protected override void OnHandleCreated(EventArgs e)
            {
                base.OnHandleCreated(e);
                if (Colors != null) ThemeListWindow(this, Colors);
            }
            protected override void WndProc(ref System.Windows.Forms.Message msg)
            {
                const int WM_ERASEBKGND = 0x0014;
                const int WM_KEYDOWN=0x100;
                if(msg.Msg==WM_ERASEBKGND) { msg.Result=new IntPtr(1); return; }
                if(msg.Msg==WM_KEYDOWN && FinishBrowse((Keys)msg.WParam.ToInt32()))return;
                base.WndProc(ref msg);
            }
            protected override void OnDropDown(EventArgs e) {
                committedIndex=SelectedIndex;if(Colors!=null)ThemeListWindow(this,Colors);base.OnDropDown(e);Invalidate();
            }
            protected override void OnDropDownClosed(EventArgs e) {
                base.OnDropDownClosed(e); Invalidate();
            }
            protected override void OnDrawItem(DrawItemEventArgs e)
            {
                if(e.Index<0 || e.Index>=Items.Count)return;
                bool selected=(e.State & DrawItemState.Selected)!=0;
                var surface=Colors==null ? BackColor : Colors.Raised;
                using(var brush=new SolidBrush(surface))e.Graphics.FillRectangle(brush,e.Bounds);
                var row=Rectangle.Inflate(e.Bounds,-3,-1);
                if(selected && row.Width>10 && row.Height>10)
                    using(var path=Rounded(row,10))
                    using(var brush=new SolidBrush(Colors==null ? SystemColors.ControlLight : Palette.Mix(surface,Colors.Text,.09)))e.Graphics.FillPath(brush,path);
                var label=e.Bounds;label.Width-=27;
                DrawValue(e.Graphics,label,GetItemText(Items[e.Index]));
                if(e.Index==committedIndex){
                    int x=row.Right-19,y=row.Top+row.Height/2;
                    e.Graphics.SmoothingMode=SmoothingMode.AntiAlias;
                    using(var pen=new Pen(Colors==null ? ForeColor : Colors.Link,1.8f))
                        e.Graphics.DrawLines(pen,new[]{new Point(x,y),new Point(x+4,y+4),new Point(x+11,y-4)});
                }
            }
            void DrawValue(Graphics g,Rectangle bounds,string value)
            {
                bounds.Inflate(-8,0);
                TextRenderer.DrawText(g,value,Font,bounds,Enabled ? ForeColor : SystemColors.GrayText,
                    TextFormatFlags.VerticalCenter|TextFormatFlags.NoPadding|TextFormatFlags.NoPrefix|TextFormatFlags.EndEllipsis|TextFormatFlags.SingleLine);
            }
            protected override void OnPaint(PaintEventArgs e)
            {
                var g=e.Graphics;
                if(Width<20||Height<12){base.OnPaint(e);return;}
                g.Clear(Parent==null ? BackColor : Parent.BackColor);g.SmoothingMode=SmoothingMode.AntiAlias;
                var bounds=Rectangle.Inflate(ClientRectangle,-1,-1);
                using(var path=Rounded(bounds,12))
                using(var fill=new SolidBrush(BackColor))
                using(var edge=new Pen(Colors==null ? ForeColor : Focused ? Colors.Link : Colors.Line,Focused ? 2 : 1)) {
                    g.FillPath(fill,path);g.DrawPath(edge,path);
                }
                int x=Width-17,y=Height/2-2;
                using(var pen=new Pen(Colors==null ? ForeColor : Colors.Muted,1.5f))
                    g.DrawLines(pen,DroppedDown ? new[]{new Point(x-4,y+4),new Point(x,y),new Point(x+4,y+4)} : new[]{new Point(x-4,y),new Point(x,y+4),new Point(x+4,y)});
                bounds.Width-=24;
                var displayed=DroppedDown && committedIndex>=0 && committedIndex<Items.Count ? Items[committedIndex] : SelectedItem;
                DrawValue(g,bounds,GetItemText(displayed));
            }
        }
        sealed class EntryButton : Button
        {
            public string LeadingIcon, TrailingIcon;
            public bool CompactRadius, SoftWhenDisabled, ServerChevron;
            public Palette CustomPalette;
            bool hot, pressed;
            Timer hoverTimer;
            readonly System.Diagnostics.Stopwatch hoverTime = new System.Diagnostics.Stopwatch();
            double hover, from;
            void SetHover(bool next) {
                hot = next;
                if (SystemInformation.HighContrast || !Motion.Enabled) {
                    if (hoverTimer != null) hoverTimer.Stop();
                    hover = next ? 1 : 0; Invalidate(); return;
                }
                from = hover; hoverTime.Restart();
                if (hoverTimer == null) {
                    hoverTimer = new Timer { Interval = 16 };
                    hoverTimer.Tick += (s, e) => {
                        double t = Math.Min(1, hoverTime.Elapsed.TotalMilliseconds / 100);
                        hover = from + ((hot ? 1 : 0) - from) * t * (2 - t); Invalidate();
                        if (t == 1) hoverTimer.Stop();
                    };
                }
                hoverTimer.Start();
            }
            protected override void OnMouseEnter(EventArgs e) { base.OnMouseEnter(e); SetHover(true); }
            protected override void OnMouseLeave(EventArgs e) { base.OnMouseLeave(e); SetHover(false); }
            protected override void Dispose(bool disposing) {
                if (disposing && hoverTimer != null) hoverTimer.Dispose();
                base.Dispose(disposing);
            }
            protected override void OnMouseDown(MouseEventArgs e) { base.OnMouseDown(e); pressed = e.Button == MouseButtons.Left; Invalidate(); }
            protected override void OnMouseUp(MouseEventArgs e) { base.OnMouseUp(e); pressed = false; Invalidate(); }
            protected override void OnPaint(PaintEventArgs e)
            {
                if (Width < 16 || Height < 16) { base.OnPaint(e); return; }
                var app = FindForm() as ChatForm;
                var theme = CustomPalette ?? (app == null ? null : app.palette);
                var role = Tag as string;
                var outside = Parent == null ? BackColor : Parent.BackColor;
                bool isServer = role == "server", isActiveServer = role == "active-server", isAddServer = role == "add-server";
                bool tile = isServer || isActiveServer || isAddServer;
                Color baseFill = BackColor;
                Color ink = Enabled ? ForeColor : (theme == null ? SystemColors.GrayText : theme.TextDim);
                if (isAddServer && theme != null) {
                    baseFill = hot ? theme.Tile : outside;
                    ink = hot ? theme.Text : theme.Muted;
                } else if (isServer && theme != null) {
                    baseFill = hot ? theme.TileHover : theme.Tile;
                    ink = hot ? theme.Text : theme.TextSecondary;
                } else if (SoftWhenDisabled && !Enabled && theme != null) {
                    baseFill = Palette.Mix(outside, theme.Accent, .22);
                    ink = Palette.Mix(baseFill, theme.Text, .45);
                }
                var visual = !Enabled ? (SoftWhenDisabled ? baseFill : outside)
                    : pressed && hot ? ControlPaint.Dark(baseFill, .1f)
                    : isActiveServer || role == "primary" ? Palette.Mix(baseFill, Color.White, .08 * hover)
                    : Palette.Mix(baseFill, ForeColor, .08 * hover);
                e.Graphics.Clear(outside); e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
                var bounds = new Rectangle(0, 0, Width - 1, Height - 1);
                int diameter = tile ? 18 : CompactRadius ? 10 : 12;
                using (var path = Rounded(bounds, diameter))
                using (var fill = new SolidBrush(visual)) {
                    e.Graphics.FillPath(fill, path);
                    if (role == "current-page") {
                        var host = FindForm() as SettingsView;
                        if (host != null) using (var bar = new SolidBrush(host.Accent)) e.Graphics.FillRectangle(bar, 2, 7, 2, Height - 14);
                    }
                    if (isAddServer && theme != null) {
                        using (var pen = new Pen(hot ? theme.Line : theme.Line)) {
                            if (!hot) pen.DashStyle = DashStyle.Dash;
                            e.Graphics.DrawPath(pen, path);
                        }
                    } else if (isServer && theme != null) {
                        using (var pen = new Pen(hot ? theme.Line : theme.Hairline)) e.Graphics.DrawPath(pen, path);
                    } else if (FlatAppearance.BorderSize > 0 && role != "primary" && !isActiveServer && !SoftWhenDisabled) {
                        using (var pen = new Pen(FlatAppearance.BorderColor)) e.Graphics.DrawPath(pen, path);
                    }
                }
                if (isAddServer) {
                    int sz = Dpi.S(15);
                    StudioIcons.Draw(e.Graphics, "plus", new Rectangle((Width - sz) / 2, (Height - sz) / 2, sz, sz), ink, 1.9f);
                } else if (ServerChevron) {
                    int chev = Dpi.S(13), pad = Dpi.S(4), rightReserve = Dpi.S(22);
                    var textFlags = TextFormatFlags.VerticalCenter | TextFormatFlags.EndEllipsis | TextFormatFlags.SingleLine | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix;
                    var measured = TextRenderer.MeasureText(e.Graphics, Text, Font, new Size(Math.Max(1, Width - rightReserve), Height), textFlags);
                    int textW = Math.Min(measured.Width, Math.Max(1, Width - rightReserve));
                    TextRenderer.DrawText(e.Graphics, Text, Font, new Rectangle(pad, 0, textW + 2, Height), ink, textFlags);
                    StudioIcons.Draw(e.Graphics, "chevron-down", new Rectangle(pad + textW + pad, (Height - chev) / 2 + 1, chev, chev), theme == null ? ink : theme.Muted, 1.8f);
                } else if (LeadingIcon != null || TrailingIcon != null) {
                    var textFlags = TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix;
                    int textW = Text.Length == 0 ? 0 : TextRenderer.MeasureText(e.Graphics, Text, Font, new Size(Width, Height), textFlags).Width;
                    int iconSize = Dpi.S(13), gap = Dpi.S(5);
                    int total = textW + (LeadingIcon != null ? iconSize + gap : 0) + (TrailingIcon != null ? iconSize + gap : 0);
                    int x = Math.Max(Dpi.S(6), (Width - total) / 2);
                    if (LeadingIcon != null) {
                        StudioIcons.Draw(e.Graphics, LeadingIcon, new Rectangle(x, (Height - iconSize) / 2, iconSize, iconSize), ink, 1.8f);
                        x += iconSize + gap;
                    }
                    if (Text.Length > 0) {
                        TextRenderer.DrawText(e.Graphics, Text, Font, new Rectangle(x, 0, textW + 2, Height), ink, textFlags);
                        x += textW + gap;
                    }
                    if (TrailingIcon != null)
                        StudioIcons.Draw(e.Graphics, TrailingIcon, new Rectangle(x, (Height - iconSize) / 2, iconSize, iconSize), ink, 2.0f);
                } else {
                    var flags = TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine;
                    if (!tile) flags |= TextFormatFlags.EndEllipsis;
                    if (TextAlign == ContentAlignment.MiddleLeft) flags |= TextFormatFlags.Left;
                    else flags |= TextFormatFlags.HorizontalCenter;
                    bool icon = AccessibleName == "Settings" && Font.Name == "Segoe MDL2 Assets";
                    if (icon || tile) flags = (flags & ~TextFormatFlags.EndEllipsis) | TextFormatFlags.NoPadding;
                    if (!UseMnemonic) flags |= TextFormatFlags.NoPrefix;
                    else if (!ShowKeyboardCues) flags |= TextFormatFlags.HidePrefix;
                    TextRenderer.DrawText(e.Graphics, Text, Font, (icon || tile) ? ClientRectangle : Rectangle.Inflate(ClientRectangle, -Math.Max(4, Padding.Left), 0),
                        ink, flags);
                }
                if (Focused && ShowFocusCues) ControlPaint.DrawFocusRectangle(e.Graphics,
                    Rectangle.Inflate(ClientRectangle, -4, -4), ink, visual);
            }
        }
    }
}
