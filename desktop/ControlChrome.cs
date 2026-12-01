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
        [StructLayout(LayoutKind.Sequential)]
        struct ComboInfo {
            public int size;
            public Rectangle item,button;
            public int buttonState;
            public IntPtr combo,edit,list;
        }
        [DllImport("user32.dll")] static extern bool GetComboBoxInfo(IntPtr combo,ref ComboInfo info);

        static void ThemeScroll(IntPtr handle,Palette colors) {
            SetWindowTheme(handle,Palette.Ink(colors.Canvas)==Color.White ? "DarkMode_Explorer" : "Explorer",null);
        }
        static void ThemeListWindow(ComboBox combo,Palette colors) {
            var info=new ComboInfo {size=Marshal.SizeOf(typeof(ComboInfo))};
            if(!GetComboBoxInfo(combo.Handle,ref info) || info.list==IntPtr.Zero)return;
            ThemeScroll(info.list,colors);
            // Older Windows versions ignore unsupported DWM attributes.
            int rounded=2,border=ColorTranslator.ToWin32(colors.Line);
            DwmSetWindowAttribute(info.list,33,ref rounded,sizeof(int));
            DwmSetWindowAttribute(info.list,34,ref border,sizeof(int));
        }

        sealed class ThemedCheck : CheckBox
        {
            public Palette Colors;
            protected override void OnPaint(PaintEventArgs e) {
                if(Colors==null || SystemInformation.HighContrast) {base.OnPaint(e);return;}
                var g=e.Graphics;g.Clear(Parent.BackColor);g.SmoothingMode=SmoothingMode.AntiAlias;
                var box=new Rectangle(1,Math.Max(1,(Height-15)/2),14,14);
                using(var path=Rounded(box,6))
                using(var fill=new SolidBrush(Checked ? Colors.Accent : Colors.Field))
                using(var edge=new Pen(Checked ? Colors.Accent : Colors.Muted)){
                    g.FillPath(fill,path);g.DrawPath(edge,path);
                }
                if(Checked)using(var pen=new Pen(Palette.Ink(Colors.Accent),1.6f))
                    g.DrawLines(pen,new[]{new Point(4,box.Top+7),new Point(7,box.Top+10),new Point(12,box.Top+4)});
                TextRenderer.DrawText(g,Text,Font,new Rectangle(20,0,Math.Max(0,Width-20),Height),Enabled?Colors.Text:Colors.Muted,
                    TextFormatFlags.VerticalCenter|TextFormatFlags.NoPadding|TextFormatFlags.SingleLine);
                if(Focused && ShowFocusCues)ControlPaint.DrawFocusRectangle(g,ClientRectangle,ForeColor,BackColor);
            }
        }
    }
}
