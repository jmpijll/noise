using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Text;
using System.IO;
using System.Runtime.InteropServices;

namespace Noise.Desktop
{
    internal static class InterfaceFont
    {
        [DllImport("gdi32.dll")]
        static extern IntPtr AddFontMemResourceEx(IntPtr data, uint length, IntPtr reserved, out uint count);

        // TextRenderer and RichEdit use GDI. FontFamily uses GDI+. Keep both registrations
        // and the font data alive for the process, without installing fonts on the machine.
        static readonly PrivateFontCollection fonts = new PrivateFontCollection();
        static readonly List<GCHandle> retained = new List<GCHandle>();
        static readonly FontFamily family = Load();

        static FontFamily Load()
        {
            foreach (var face in new[] { "Figtree-Regular.ttf", "Figtree-Bold.ttf" })
            using (var stream = typeof(InterfaceFont).Assembly.GetManifestResourceStream(face))
            using (var buffer = new MemoryStream()) {
                if (stream == null) return null;
                stream.CopyTo(buffer);
                var data = buffer.ToArray();
                var pin = GCHandle.Alloc(data, GCHandleType.Pinned);
                retained.Add(pin);
                uint count;
                if (AddFontMemResourceEx(pin.AddrOfPinnedObject(), (uint)data.Length, IntPtr.Zero, out count) == IntPtr.Zero)
                    return null;
                fonts.AddMemoryFont(pin.AddrOfPinnedObject(), data.Length);
            }
            return fonts.Families[0];
        }

        public static Font Create()
        {
            return Create(9.75f, FontStyle.Regular);
        }

        public static Font Create(float size, FontStyle style)
        {
            return family == null ? new Font("Segoe UI", size, style) : new Font(family, size, style);
        }
    }
}
