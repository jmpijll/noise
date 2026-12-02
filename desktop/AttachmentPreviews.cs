using System;
using System.Collections.Generic;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using System.Windows.Forms;
using System.Windows.Media.Imaging;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm
    {
        sealed class Thumbnail
        {
            public byte[] Png;
            public int Width, Height;

            // Limit decoded surfaces independently of the host's compressed upload limit.
            public static Thumbnail Read(Stream input, string type, int maxWidth, int maxHeight)
            {
                var prefix = new byte[16];
                if (input.Read(prefix, 0, prefix.Length) < prefix.Length) return null;
                string tag = System.Text.Encoding.ASCII.GetString(prefix);
                bool matches;
                switch (type) {
                    case "image/png": matches = prefix.Take(8).SequenceEqual(new byte[] { 137, 80, 78, 71, 13, 10, 26, 10 }); break;
                    case "image/jpeg": matches = prefix[0] == 255 && prefix[1] == 216 && prefix[2] == 255; break;
                    case "image/gif": matches = tag.StartsWith("GIF87a") || tag.StartsWith("GIF89a"); break;
                    case "image/webp": matches = tag.StartsWith("RIFF") && tag.Substring(8, 4) == "WEBP"; break;
                    case "image/avif": matches = tag.Substring(4, 4) == "ftyp"; break;
                    default: return null;
                }
                if (!matches) return null;
                input.Position = 0;
                var header = BitmapDecoder.Create(input, BitmapCreateOptions.DelayCreation | BitmapCreateOptions.IgnoreColorProfile, BitmapCacheOption.None).Frames[0];
                int w = header.PixelWidth, h = header.PixelHeight;
                if (w <= 0 || h <= 0 || (long)w * h > 64L * 1024 * 1024) return null;
                double scale = Math.Min(1, Math.Min((double)maxWidth / w, (double)maxHeight / h));
                input.Position = 0;
                var frame = new BitmapImage();
                frame.BeginInit();
                frame.CacheOption = BitmapCacheOption.OnLoad;
                frame.CreateOptions = BitmapCreateOptions.IgnoreColorProfile;
                frame.StreamSource = input;
                frame.DecodePixelWidth = Math.Max(1, (int)Math.Round(w * scale));
                frame.DecodePixelHeight = Math.Max(1, (int)Math.Round(h * scale));
                frame.EndInit();
                var encoder = new PngBitmapEncoder();
                encoder.Frames.Add(BitmapFrame.Create(frame));
                using (var bytes = new MemoryStream()) {
                    encoder.Save(bytes);
                    return new Thumbnail { Png = bytes.ToArray(), Width = frame.PixelWidth, Height = frame.PixelHeight };
                }
            }
            public string ToRtf(float dpi, Color matte)
            {
                // Framework RichEdit reliably paints device-independent bitmaps, at the requested on-screen size.
                using (var input = new MemoryStream(Png))
                using (var original = Image.FromStream(input))
                using (var bitmap = new Bitmap(Width, Height, System.Drawing.Imaging.PixelFormat.Format24bppRgb))
                using (var g = Graphics.FromImage(bitmap))
                using (var bytes = new MemoryStream()) {
                    g.Clear(matte);
                    g.DrawImageUnscaled(original, 0, 0);
                    bitmap.Save(bytes, System.Drawing.Imaging.ImageFormat.Bmp);
                    return @"{\pict\dibitmap0\picw" + Width + @"\pich" + Height +
                        @"\picwgoal" + (int)Math.Round(Width * 1440.0 / dpi) + @"\pichgoal" + (int)Math.Round(Height * 1440.0 / dpi) + " " +
                        BitConverter.ToString(bytes.GetBuffer(), 14, (int)bytes.Length - 14).Replace("-", "") + "}";
                }
            }
        }

        readonly FlowLayoutPanel draftShelf = new BufferedFlowPanel {
            Dock = DockStyle.Top, Height = Dpi.S(86), AutoScroll = true, WrapContents = false, Margin = Dpi.Pad(16, 3, 16, 0),
            Tag = "stage", AccessibleName = "Attachments to send", Visible = false
        };
        string[] shownDraftFiles = new string[0];

        void UpdateDraftShelf(string[] paths)
        {
            draftShelf.Enabled = !busy;
            if (shownDraftFiles.SequenceEqual(paths)) return;
            shownDraftFiles = paths;
            draftShelf.SuspendLayout();
            try {
                while (draftShelf.Controls.Count > 0) draftShelf.Controls[0].Dispose();
                foreach (var path in paths) {
                    var name = Path.GetFileName(path);
                    var card = new BufferedPanel { Width = Dpi.S(204), Height = Dpi.S(64), Margin = Dpi.Pad(0, 0, 6, 0), Tag = "card" };
                    var image = new PictureBox { SizeMode = PictureBoxSizeMode.Zoom, Bounds = new Rectangle(Dpi.S(4), Dpi.S(4), Dpi.S(60), Dpi.S(56)),
                        AccessibleName = "Preview of " + name, Visible = false };
                    var label = new Label { Text = name, UseMnemonic = false, AutoEllipsis = true, TextAlign = ContentAlignment.MiddleLeft,
                        Bounds = new Rectangle(Dpi.S(8), Dpi.S(5), Dpi.S(151), Dpi.S(54)), AccessibleName = name };
                    var remove = new ChromeButton("","close") { AccessibleName = "Remove " + name, Bounds = new Rectangle(Dpi.S(168), Dpi.S(19), Dpi.S(28), Dpi.S(26)) };
                    remove.Click += (sender, args) => {
                        if (selected == null || busy) return;
                        stagedFiles[selected.channel_id].Remove(path);
                        ReleaseImage(path);
                        UpdateControls();
                    };
                    image.Disposed += (sender, args) => { if (image.Image != null) image.Image.Dispose(); };
                    card.Controls.AddRange(new Control[] { image, label, remove });
                    draftShelf.Controls.Add(card);
                    if (palette != null) PaintControls(card, palette.Tile);
                    LoadDraftThumbnail(path, image, label);
                }
                draftShelf.Visible = paths.Length > 0;
            } finally { draftShelf.ResumeLayout(); }
        }

        static async void LoadDraftThumbnail(string path, PictureBox image, Label label)
        {
            string ext = Path.GetExtension(path).ToLowerInvariant();
            if (!(new[] { ".png", ".jpg", ".jpeg", ".gif", ".webp", ".avif" }).Contains(ext)) return;
            var type = "image/" + (ext == ".jpg" ? "jpeg" : ext.Substring(1));
            try {
                var thumb = await Task.Run(() => {
                    using (var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read | FileShare.Delete))
                        return Thumbnail.Read(stream, type, Dpi.S(96), Dpi.S(60));
                });
                if (thumb == null || image.IsDisposed || image.Disposing) return;
                using (var bytes = new MemoryStream(thumb.Png))
                using (var decoded = Image.FromStream(bytes)) image.Image = new Bitmap(decoded);
                image.Show();
                label.SetBounds(Dpi.S(69), Dpi.S(5), Dpi.S(94), Dpi.S(54));
            } catch (Exception ex) {
                if (!PreviewError(ex)) throw;
            }
        }

        sealed class ChatPreview
        {
            public Attachment File;
            public string Rtf;
            public DateTime RetryAfter;
        }

        // Entries are scoped to one member, channel and visible page. Only one transfer is in flight.
        readonly Dictionary<string, ChatPreview> chatPreviews = new Dictionary<string, ChatPreview>();
        System.Threading.CancellationTokenSource previewScope = new System.Threading.CancellationTokenSource();

        void ResetChatPreviews()
        {
            previewScope.Cancel();
            previewScope.Dispose();
            previewScope = new System.Threading.CancellationTokenSource();
            chatPreviews.Clear();
        }
        Task previewWork = Task.FromResult(0);

        static bool PreviewError(Exception error)
        {
            return error is IOException || error is UnauthorizedAccessException || error is FormatException ||
                error is NotSupportedException || error is ArgumentException || error is System.Runtime.InteropServices.COMException;
        }

        void SyncChatPreviews()
        {
            var current = new HashSet<string>();
            foreach (var m in page.messages) {
                if (m.expires_at_ms <= page.server_time_ms + checkedPage.ElapsedMilliseconds) continue;
                foreach (var file in m.attachments) {
                    if (!file.inline || String.IsNullOrEmpty(file.sha256)) continue;
                    current.Add(file.attachment_id);
                    ChatPreview old;
                    if (!chatPreviews.TryGetValue(file.attachment_id, out old) || old.File.sha256 != file.sha256)
                        chatPreviews[file.attachment_id] = new ChatPreview { File = file };
                }
            }
            foreach (var id in chatPreviews.Keys.Where(k => !current.Contains(k)).ToArray()) chatPreviews.Remove(id);
            if (previewWork.IsCompleted) previewWork = ReadChatPreviews();
        }

        async Task ReadChatPreviews()
        {
            while (!IsDisposed && !Disposing && selected != null && page != null) {
                var item = chatPreviews.Values.FirstOrDefault(x => x.Rtf == null && x.RetryAfter <= DateTime.UtcNow);
                if (item == null) return;
                string path = Path.Combine(profiles, ".preview-" + Guid.NewGuid().ToString("N"));
                try {
                    var token = previewScope.Token;
                    using (var bytes = new FileStream(path, FileMode.CreateNew, FileAccess.ReadWrite, FileShare.None, 65536, FileOptions.DeleteOnClose)) {
                        await client.FetchPreview(membership, selected.channel_id, item.File, bytes, token);
                        token.ThrowIfCancellationRequested();
                        bytes.Position = 0;
                        float dpi;
                        using (var gfx = feed.CreateGraphics()) dpi = gfx.DpiX;
                        Color matte = palette.Bar;
                        item.Rtf = await Task.Run(() => {
                            var thumb = Thumbnail.Read(bytes, item.File.content_type, 340, 220);
                            return thumb == null ? "" : thumb.ToRtf(dpi, matte);
                        }, token);
                    }
                } catch (OperationCanceledException) {
                    continue;
                } catch (Exception ex) {
                    if (!PreviewError(ex)) throw;
                    item.RetryAfter = ex is IOException && !(ex is System.IO.FileFormatException)
                        ? DateTime.UtcNow.AddSeconds(30) : DateTime.MaxValue;
                }
                ChatPreview visible;
                if (!IsDisposed && page != null && chatPreviews.TryGetValue(item.File.attachment_id, out visible) &&
                    visible == item && !String.IsNullOrEmpty(item.Rtf)) RenderWorkspaceHistory(true);
            }
        }
    }
}
