using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Runtime.InteropServices;
using System.Windows.Forms;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm
    {
        [DllImport("uxtheme.dll", CharSet=CharSet.Unicode)]
        static extern int SetWindowTheme(IntPtr hwnd,string theme,string classes);
        [DllImport("dwmapi.dll")]
        static extern int DwmSetWindowAttribute(IntPtr hwnd,int attribute,ref int value,int size);
        [DllImport("user32.dll")]
        static extern bool RedrawWindow(IntPtr hwnd,IntPtr lprcUpdate,IntPtr hrgnUpdate,uint flags);
        [StructLayout(LayoutKind.Sequential)]
        struct ComboInfo {
            public int size;
            public Rectangle item,button;
            public int buttonState;
            public IntPtr combo,edit,list;
        }
        [DllImport("user32.dll")] static extern bool GetComboBoxInfo(IntPtr combo,ref ComboInfo info);

        const int WM_SETREDRAW = 0x000B;
        const uint RDW_INVALIDATE = 0x0001;
        const uint RDW_ERASE = 0x0004;
        const uint RDW_ALLCHILDREN = 0x0080;
        const uint RDW_UPDATENOW = 0x0100;
        const uint RDW_FRAME = 0x0400;

        static void FreezeRedraw(Control c, bool freeze) {
            if (c == null || c.IsDisposed || !c.IsHandleCreated) return;
            SendMessage(c.Handle, WM_SETREDRAW, freeze ? IntPtr.Zero : new IntPtr(1), IntPtr.Zero);
            if (!freeze) {
                RedrawWindow(c.Handle, IntPtr.Zero, IntPtr.Zero, RDW_ERASE | RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_UPDATENOW);
            }
        }

        // Uses Windows 11 DWM GPU-composited anti-aliased rounded corners & hairline border
        // instead of jagged Win32 SetWindowRgn clipping. Returns true when DWM handles rounding.
        static bool ApplyDwmSurface(Form form, Palette colors, bool smallCorner = false) {
            if (form == null || form.IsDisposed || !form.IsHandleCreated) return false;
            bool systemColors = SystemInformation.HighContrast;
            int dark = colors != null && !systemColors && colors.IsDark ? 1 : 0;
            DwmSetWindowAttribute(form.Handle, 20, ref dark, sizeof(int));
            int corner = smallCorner ? 3 : 2; // DWMWCP_ROUNDSMALL=3, DWMWCP_ROUND=2
            int hr = DwmSetWindowAttribute(form.Handle, 33, ref corner, sizeof(int));
            if (hr == 0) {
                if (form.Region != null) {
                    var old = form.Region;
                    form.Region = null;
                    old.Dispose();
                }
                if (colors != null) {
                    int border = systemColors ? -1 : ColorTranslator.ToWin32(colors.StrongLine);
                    DwmSetWindowAttribute(form.Handle, 34, ref border, sizeof(int));
                }
                return true;
            }
            return false;
        }

        static void ThemeScroll(IntPtr handle,Palette colors) {
            SetWindowTheme(handle,Palette.Ink(colors.Canvas)==Color.White ? "DarkMode_Explorer" : "Explorer",null);
        }
        static void ThemeListWindow(ComboBox combo,Palette colors) {
            if (combo == null || combo.IsDisposed || !combo.IsHandleCreated || colors == null) return;
            var info=new ComboInfo {size=Marshal.SizeOf(typeof(ComboInfo))};
            if(!GetComboBoxInfo(combo.Handle,ref info) || info.list==IntPtr.Zero)return;
            ThemeScroll(info.list,colors);
            // Older Windows versions ignore unsupported DWM attributes.
            int dark = !SystemInformation.HighContrast && colors.IsDark ? 1 : 0;
            int rounded=2,border=ColorTranslator.ToWin32(colors.StrongLine);
            DwmSetWindowAttribute(info.list,20,ref dark,sizeof(int));
            DwmSetWindowAttribute(info.list,33,ref rounded,sizeof(int));
            DwmSetWindowAttribute(info.list,34,ref border,sizeof(int));
        }

        sealed class ThemedCheck : CheckBox
        {
            public Palette Colors;
            protected override void OnPaint(PaintEventArgs e) {
                if(Colors==null || SystemInformation.HighContrast) {base.OnPaint(e);return;}
                var g=e.Graphics;g.Clear(Parent.BackColor);g.SmoothingMode=SmoothingMode.AntiAlias;
                int sz=Dpi.S(14), textX=Dpi.S(20);
                var box=new Rectangle(1,Math.Max(1,(Height-sz-1)/2),sz,sz);
                using(var path=Rounded(box,Dpi.S(6)))
                using(var fill=new SolidBrush(Checked ? Colors.Accent : Colors.Field))
                using(var edge=new Pen(Checked ? Colors.Accent : Colors.Muted)){
                    g.FillPath(fill,path);g.DrawPath(edge,path);
                }
                if(Checked)using(var pen=new Pen(Palette.Ink(Colors.Accent),Dpi.Sf(1.6f)))
                    g.DrawLines(pen,new[]{new Point(box.Left+Dpi.S(3),box.Top+Dpi.S(7)),new Point(box.Left+Dpi.S(6),box.Top+Dpi.S(10)),new Point(box.Left+Dpi.S(11),box.Top+Dpi.S(4))});
                TextRenderer.DrawText(g,Text,Font,new Rectangle(textX,0,Math.Max(0,Width-textX),Height),Enabled?Colors.Text:Colors.Muted,
                    TextFormatFlags.VerticalCenter|TextFormatFlags.NoPadding|TextFormatFlags.SingleLine);
                if(Focused && ShowFocusCues)ControlPaint.DrawFocusRectangle(g,ClientRectangle,ForeColor,BackColor);
            }
        }
    }
}
