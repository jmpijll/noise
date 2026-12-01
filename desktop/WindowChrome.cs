using System;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Windows.Forms;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm
    {
        const int WindowCaption = 0x00c00000;
        const int CaptionHit = 2, NonClientLeftDown = 0xa1, NonClientRightUp = 0xa5;
        readonly Button maximizeWindow = WindowButton("Maximize", "\uE922");
        [DllImport("user32.dll")] static extern bool ReleaseCapture();
        [DllImport("user32.dll")] static extern IntPtr SendMessage(IntPtr hwnd, int msg, IntPtr wParam, IntPtr lParam);

        protected override void OnHandleCreated(EventArgs e)
        {
            base.OnHandleCreated(e);
            ThemeSizingFrame();
        }

        void ThemeSizingFrame()
        {
            if (!IsHandleCreated || palette == null) return;
            bool systemColors = SystemInformation.HighContrast;
            int dark = !systemColors && palette.IsDark ? 1 : 0;
            int caption = systemColors ? -1 : ColorTranslator.ToWin32(palette.Bar);
            int border = systemColors ? -1 : ColorTranslator.ToWin32(palette.Line);
            DwmSetWindowAttribute(Handle, 20, ref dark, sizeof(int));
            DwmSetWindowAttribute(Handle, 35, ref caption, sizeof(int));
            DwmSetWindowAttribute(Handle, 34, ref border, sizeof(int));
        }

        // Retain the native sizing frame, system menu and taskbar window styles.
        protected override CreateParams CreateParams {
            get {
                var parameters = base.CreateParams;
                parameters.Style &= ~WindowCaption;
                return parameters;
            }
        }

        static Button WindowButton(string name, string glyph)
        {
            return new Button { Text = glyph, AccessibleName = name, Tag = "window-ctrl",
                Font = new Font("Segoe MDL2 Assets", 8.5f), Dock = DockStyle.Fill,
                Margin = Padding.Empty, Padding = Padding.Empty, FlatStyle = FlatStyle.Flat };
        }

        void AddWindowControls(TableLayoutPanel header, Control logo, Control crumbs)
        {
            var minimize = WindowButton("Minimize", "\uE921");
            var close = WindowButton("Close", "\uE8BB");
            close.FlatAppearance.MouseOverBackColor = Color.FromArgb(196, 43, 28);
            header.Controls.Add(minimize, 4, 0);
            header.Controls.Add(maximizeWindow, 5, 0);
            header.Controls.Add(close, 6, 0);
            minimize.Click += (s, e) => WindowState = FormWindowState.Minimized;
            maximizeWindow.Click += (s, e) => ToggleMaximized();
            close.Click += (s, e) => Close();
            SizeChanged += (s, e) => {
                bool full = WindowState == FormWindowState.Maximized;
                maximizeWindow.Text = full ? "\uE923" : "\uE922";
                maximizeWindow.AccessibleName = full ? "Restore" : "Maximize";
            };

            MouseEventHandler titleMouse = (s, e) => {
                if (e.Button != MouseButtons.Left && e.Button != MouseButtons.Right) return;
                if (e.Button == MouseButtons.Left && e.Clicks == 2) { ToggleMaximized(); return; }
                var point = ((Control)s).PointToScreen(e.Location);
                var coords = new IntPtr(unchecked((point.Y << 16) | (point.X & 0xffff)));
                ReleaseCapture();
                SendMessage(Handle, e.Button == MouseButtons.Left ? NonClientLeftDown : NonClientRightUp,
                    new IntPtr(CaptionHit), coords);
            };
            foreach (Control surface in new Control[] { header, logo, wordmark, crumbs, currentServerLabel, crumbSlash, crumbRoom })
                surface.MouseDown += titleMouse;
        }

        void ToggleMaximized()
        {
            WindowState = WindowState == FormWindowState.Maximized ? FormWindowState.Normal : FormWindowState.Maximized;
        }
    }
}
