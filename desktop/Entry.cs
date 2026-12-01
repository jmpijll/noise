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
            welcome.MinimumSize = new Size(340,0); welcome.MaximumSize = new Size(340,0);
            center.Controls.Add(welcome); entry.Controls.Add(center);
            Action fit = () => center.Height = Math.Max(entry.ClientSize.Height, welcome.Height + Font.Height * 2);
            entry.SizeChanged += (s,e) => fit(); welcome.SizeChanged += (s,e) => fit();

            var brand = new FlowLayoutPanel { AutoSize = true, WrapContents = false, Margin = new Padding(0,0,0,20) };
            var mark = new PictureBox { Size = new Size(36,36), SizeMode = PictureBoxSizeMode.Zoom,
                Image = ImageResource("icon"), Margin = new Padding(0,0,7,0) };
            welcomeMark.Size = new Size(102,36); welcomeMark.Margin = Padding.Empty;
            welcomeMark.SizeMode = PictureBoxSizeMode.Zoom; welcomeMark.AccessibleName = "Noise";
            brand.Controls.Add(mark); brand.Controls.Add(welcomeMark); Append(welcome,brand);
            Disposed += (s,e) => mark.Image.Dispose();
            entryTitle.Font = new Font(Font.FontFamily, 19.5f, FontStyle.Bold);
            entryTitle.Margin = new Padding(0,0,0,10); Append(welcome,entryTitle);
            entryNote.Tag = "muted"; entryNote.Margin = new Padding(0,0,0,14); Append(welcome,entryNote);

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
            entryStatus.MaximumSize = new Size(340,0); entryStatus.Tag = "muted";
            entryStatus.Margin = new Padding(0,8,0,0); Append(welcome,entryStatus);
            status.TextChanged += (s,e) => {
                if (membership == null) { entryStatus.Text = status.Text; entryStatus.Visible = status.Text.Length > 0; }
            };
        }
        TableLayoutPanel EntryPage(EntryMode mode)
        {
            var page = Stack(); entryPages.Add(mode,page); Append(welcome,page); return page;
        }
        void EntryInput(TableLayoutPanel page, string caption, TextBox field, bool browse)
        {
            var label = LabelFor(caption); label.Font = new Font(Font,FontStyle.Bold);
            label.Margin = new Padding(0,0,0,5); Append(page,label);
            field.AccessibleName = caption; field.BorderStyle = BorderStyle.None;
            field.Anchor = AnchorStyles.Left | AnchorStyles.Right; field.Margin = Padding.Empty;
            var shell = new EntryField { Dock = DockStyle.Top, Height = 40, Padding = new Padding(11,2,8,2),
                Margin = new Padding(0,0,0,14), ColumnCount = browse ? 2 : 1, RowCount = 1 };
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
            var button = new EntryButton { Text = text, Tag = "primary", Height = 40, Dock = DockStyle.Top,
                Font = new Font(Font,FontStyle.Bold), Margin = new Padding(0,0,0,8) };
            button.Click += async (s,e) => await Act(action);
            entryActions.Add(mode,button); Append(page,button);
        }
        void EntryLink(EntryMode mode, string text)
        {
            var button = ButtonFor(text); button.Tag = "link"; button.Anchor = AnchorStyles.None;
            button.Padding = new Padding(5,1,5,1); button.Margin = Padding.Empty;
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
        sealed class EntryField : TableLayoutPanel
        {
            protected override void OnPaintBackground(PaintEventArgs e)
            {
                if (Width < 16 || Height < 16) { base.OnPaintBackground(e); return; }
                var form = FindForm() as ChatForm;
                e.Graphics.Clear(Parent.BackColor); e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
                using (var path = Rounded(new Rectangle(1,1,Width-3,Height-3),12))
                using (var fill = new SolidBrush(BackColor))
                using (var line = new Pen(form == null || form.palette == null ? ForeColor :
                    ContainsFocus ? form.palette.Link : form.palette.Line, ContainsFocus ? 2 : 1)) {
                    e.Graphics.FillPath(fill,path); e.Graphics.DrawPath(line,path);
                }
            }
        }
        sealed class EntryButton : Button
        {
            bool hot, pressed;
            protected override void OnMouseEnter(EventArgs e) { base.OnMouseEnter(e); hot = true; Invalidate(); }
            protected override void OnMouseLeave(EventArgs e) { base.OnMouseLeave(e); hot = false; Invalidate(); }
            protected override void OnMouseDown(MouseEventArgs e) { base.OnMouseDown(e); pressed = e.Button == MouseButtons.Left; Invalidate(); }
            protected override void OnMouseUp(MouseEventArgs e) { base.OnMouseUp(e); pressed = false; Invalidate(); }
            protected override void OnPaint(PaintEventArgs e)
            {
                if (Width < 16 || Height < 16) { base.OnPaint(e); return; }
                var outside=Parent==null ? BackColor : Parent.BackColor;
                var visual=pressed && hot ? ControlPaint.Dark(BackColor,.1f) : hot ? ControlPaint.Light(BackColor,.12f) : BackColor;
                e.Graphics.Clear(outside); e.Graphics.SmoothingMode=SmoothingMode.AntiAlias;
                var bounds=new Rectangle(0,0,Width-1,Height-1);
                using(var path=Rounded(bounds,12))
                using(var fill=new SolidBrush(Enabled ? visual : outside)) {
                    e.Graphics.FillPath(fill,path);
                    if(FlatAppearance.BorderSize>0 && Tag as string!="primary") {
                        using(var pen=new Pen(FlatAppearance.BorderColor)) e.Graphics.DrawPath(pen,path);
                    }
                }
                var flags=TextFormatFlags.VerticalCenter|TextFormatFlags.EndEllipsis|TextFormatFlags.SingleLine;
                if(TextAlign==ContentAlignment.MiddleLeft)flags|=TextFormatFlags.Left;
                else flags|=TextFormatFlags.HorizontalCenter;
                if(!ShowKeyboardCues)flags|=TextFormatFlags.HidePrefix;
                TextRenderer.DrawText(e.Graphics,Text,Font,Rectangle.Inflate(ClientRectangle,-Math.Max(4,Padding.Left),0),
                    Enabled ? ForeColor : SystemColors.GrayText,flags);
                if (Focused && ShowFocusCues) ControlPaint.DrawFocusRectangle(e.Graphics,
                    Rectangle.Inflate(ClientRectangle,-5,-5), ForeColor, BackColor);
            }
        }
    }
}
