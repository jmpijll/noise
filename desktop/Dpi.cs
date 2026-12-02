using System;
using System.Drawing;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Windows.Forms;

namespace Noise.Desktop
{
    internal static class Dpi
    {
        [DllImport("user32.dll")] static extern bool SetProcessDpiAwarenessContext(IntPtr value);
        [DllImport("shcore.dll")] static extern int SetProcessDpiAwareness(int awareness);
        [DllImport("user32.dll")] static extern bool SetProcessDPIAware();
        [DllImport("user32.dll")] static extern uint GetDpiForSystem();
        [DllImport("user32.dll")] static extern uint GetDpiForWindow(IntPtr hwnd);
        [DllImport("user32.dll")] static extern IntPtr SendMessage(IntPtr hwnd, int msg, IntPtr wParam, IntPtr lParam);

        static float factor = 1f;

        public static float Factor { get { return factor; } }

        public static void EnableAwareness()
        {
            try {
                // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = -4
                if (!SetProcessDpiAwarenessContext(new IntPtr(-4))) {
                    try { SetProcessDpiAwareness(2); }
                    catch (EntryPointNotFoundException) { SetProcessDPIAware(); }
                    catch (DllNotFoundException) { SetProcessDPIAware(); }
                }
            } catch (EntryPointNotFoundException) {
                try { SetProcessDpiAwareness(2); }
                catch { try { SetProcessDPIAware(); } catch {} }
            } catch (DllNotFoundException) {
                try { SetProcessDPIAware(); } catch {}
            }
            RefreshSystemFactor();
        }

        public static void RefreshSystemFactor()
        {
            try {
                uint dpi = GetDpiForSystem();
                if (dpi >= 72 && dpi <= 576) { factor = dpi / 96f; return; }
            } catch (EntryPointNotFoundException) {}
            catch (DllNotFoundException) {}
            try {
                using (var g = Graphics.FromHwnd(IntPtr.Zero))
                    if (g.DpiX >= 72 && g.DpiX <= 576) factor = g.DpiX / 96f;
            } catch { factor = 1f; }
        }

        public static float For(Control c)
        {
            if (c != null && c.IsHandleCreated) {
                try {
                    uint dpi = GetDpiForWindow(c.Handle);
                    if (dpi >= 72 && dpi <= 576) return dpi / 96f;
                } catch (EntryPointNotFoundException) {}
                catch (DllNotFoundException) {}
            }
            return factor;
        }

        public static bool UpdateFactor(uint dpi)
        {
            if (dpi < 72 || dpi > 576) return false;
            float next = dpi / 96f;
            if (Math.Abs(next - factor) < 0.01f) return false;
            factor = next;
            return true;
        }

        [StructLayout(LayoutKind.Sequential)]
        struct FLASHWINFO { public uint cbSize; public IntPtr hwnd; public uint dwFlags; public uint uCount; public uint dwTimeout; }
        [DllImport("user32.dll")] static extern bool FlashWindowEx(ref FLASHWINFO pwfi);

        public static void FlashTaskbar(Form form)
        {
            if (form == null || !form.IsHandleCreated || form.IsDisposed) return;
            try {
                var info = new FLASHWINFO {
                    cbSize = (uint)Marshal.SizeOf(typeof(FLASHWINFO)),
                    hwnd = form.Handle,
                    dwFlags = 3 | 12, // FLASHW_ALL | FLASHW_TIMERNOFG
                    uCount = 3,
                    dwTimeout = 0,
                };
                FlashWindowEx(ref info);
            } catch {}
        }

        public static int S(int px) { return (int)Math.Round(px * factor); }
        public static int S(int px, Control c) { return (int)Math.Round(px * For(c)); }
        public static float Sf(float px) { return px * factor; }
        public static float Sf(float px, Control c) { return px * For(c); }
        public static Size Sz(int w, int h) { return new Size(S(w), S(h)); }
        public static Padding Pad(int all) { int v = S(all); return new Padding(v); }
        public static Padding Pad(int l, int t, int r, int b) { return new Padding(S(l), S(t), S(r), S(b)); }

        public static void EnableTreeDoubleBuffer(TreeView tree)
        {
            // OwnerDrawAll TreeViews use BufferedTreeView's WM_ERASEBKGND handling instead of
            // TVS_EX_DOUBLEBUFFER, which can flash white under ComCtl32 on Windows 11.
        }
    }

    internal class BufferedTreeView : TreeView
    {
        [DllImport("user32.dll")] static extern IntPtr SendMessage(IntPtr hwnd, int msg, IntPtr wParam, IntPtr lParam);

        void SyncBackColor()
        {
            if (IsHandleCreated)
                SendMessage(Handle, 0x111D /* TVM_SETBKCOLOR */, IntPtr.Zero, new IntPtr(ColorTranslator.ToWin32(BackColor)));
        }
        protected override void OnHandleCreated(EventArgs e)
        {
            base.OnHandleCreated(e);
            SyncBackColor();
        }
        protected override void OnBackColorChanged(EventArgs e)
        {
            base.OnBackColorChanged(e);
            SyncBackColor();
        }
        protected override void WndProc(ref System.Windows.Forms.Message m)
        {
            if (m.Msg == 0x0014 && m.WParam != IntPtr.Zero && ClientSize.Width > 0 && ClientSize.Height > 0) // WM_ERASEBKGND
            {
                using (var g = Graphics.FromHdc(m.WParam))
                using (var brush = new SolidBrush(BackColor))
                    g.FillRectangle(brush, ClientRectangle);
                m.Result = (IntPtr)1;
                return;
            }
            base.WndProc(ref m);
        }
    }

    internal class BufferedPanel : Panel
    {
        public BufferedPanel()
        {
            DoubleBuffered = true;
            SetStyle(ControlStyles.OptimizedDoubleBuffer | ControlStyles.AllPaintingInWmPaint | ControlStyles.ResizeRedraw, true);
            UpdateStyles();
        }
    }

    internal class BufferedFlowPanel : FlowLayoutPanel
    {
        public BufferedFlowPanel()
        {
            DoubleBuffered = true;
            SetStyle(ControlStyles.OptimizedDoubleBuffer | ControlStyles.AllPaintingInWmPaint, true);
            UpdateStyles();
        }
    }

    internal class BufferedTablePanel : TableLayoutPanel
    {
        public BufferedTablePanel()
        {
            DoubleBuffered = true;
            SetStyle(ControlStyles.OptimizedDoubleBuffer | ControlStyles.AllPaintingInWmPaint, true);
            UpdateStyles();
        }
    }

    internal static class DesktopLog
    {
        static readonly object gate = new object();
        static string logPath;

        public static void Init(string baseDir)
        {
            try {
                string dir = Path.Combine(baseDir, "logs");
                Directory.CreateDirectory(dir);
                logPath = Path.Combine(dir, "noise-desktop.log");
                var info = new FileInfo(logPath);
                if (info.Exists && info.Length > 512 * 1024) {
                    string prev = logPath + ".1";
                    if (File.Exists(prev)) File.Delete(prev);
                    File.Move(logPath, prev);
                }
            } catch {}
        }

        public static void Write(string category, string message)
        {
            if (String.IsNullOrEmpty(logPath) || String.IsNullOrEmpty(message)) return;
            string safe = Sanitize(message);
            string line = DateTime.UtcNow.ToString("yyyy-MM-dd HH:mm:ss.fff") + " [" + category + "] " + safe + Environment.NewLine;
            lock (gate) {
                try { File.AppendAllText(logPath, line, new UTF8Encoding(false)); }
                catch {}
            }
        }

        static string Sanitize(string text)
        {
            if (text.Length > 400) text = text.Substring(0, 400) + "...";
            return text.Replace('\r', ' ').Replace('\n', ' ');
        }
    }
}
