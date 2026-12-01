using System;
using System.Collections.Generic;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm
    {
        readonly Button filesButton = ButtonFor("Files");
        readonly Dictionary<long, List<string>> stagedFiles = new Dictionary<long, List<string>>();
        readonly HashSet<string> temporaryImages = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        QueuedPost[] queuedPosts = new QueuedPost[0];

        string[] SelectedFiles()
        {
            List<string> files;
            return selected != null && stagedFiles.TryGetValue(selected.channel_id, out files) ? files.ToArray() : new string[0];
        }
        void ClearFiles()
        {
            foreach (var path in temporaryImages.ToArray()) ReleaseImage(path);
            stagedFiles.Clear();
            queuedPosts = new QueuedPost[0];
        }
        void ReleaseImage(string path)
        {
            if (!temporaryImages.Contains(path)) return;
            try { File.Delete(path); temporaryImages.Remove(path); }
            catch (IOException) {} catch (UnauthorizedAccessException) {}
        }
        void StageImage(Image image)
        {
            var path = Path.Combine(Path.GetTempPath(), "Noise screenshot " + Guid.NewGuid().ToString("N") + ".png");
            try {
                using (var stream = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None)) {
                    temporaryImages.Add(path);
                    image.Save(stream, System.Drawing.Imaging.ImageFormat.Png);
                }
                StageFiles(new[] { path });
            } catch { ReleaseImage(path); throw; }
        }
        void SetupFileInput()
        {
            FormClosed += (s,e) => ClearFiles();
            compose.KeyDown += (s,e) => {
                if (!e.Control || e.KeyCode != Keys.V || selected == null || busy) return;
                try {
                    if (Clipboard.ContainsFileDropList()) {
                        e.SuppressKeyPress = true;
                        StageFiles(Clipboard.GetFileDropList().Cast<string>());
                    } else if (Clipboard.ContainsImage()) {
                        e.SuppressKeyPress = true;
                        using (var image = Clipboard.GetImage()) if (image != null) StageImage(image);
                    }
                } catch (Exception ex) { status.Text = ex.Message; }
            };
        }
        void UpdateFileControls()
        {
            var count = SelectedFiles().Length;
            filesButton.Enabled = !busy && membership != null && (selected != null || queuedPosts.Length != 0);
            filesButton.Text = count > 0 ? "Files (" + count + ")" :
                queuedPosts.Length > 0 ? "Files / Outbox (" + queuedPosts.Length + ")" : "Files";
        }
        static string MenuName(string name) { return name.Replace("&", "&&"); }
        async Task FileAction(Func<Task> action)
        {
            try { await action(); }
            catch (SessionEnded) { throw; }
            catch (IOException ex) { status.Text = ex.Message; }
            catch (ArgumentException ex) { status.Text = ex.Message; }
            catch (UnauthorizedAccessException) { status.Text = "Windows denied access to that file."; }
        }
        static string SafeSaveName(string name)
        {
            // A filename supplied by a peer is display metadata. It must not choose a path,
            // NTFS stream, reserved device, or parent directory for the Save dialog.
            if (String.IsNullOrWhiteSpace(name)) return "attachment";
            var leaf = new string(name.Replace('/', '\\').Split('\\').Last()
                .Select(ch => Path.GetInvalidFileNameChars().Contains(ch) ? '_' : ch).ToArray()).TrimEnd(' ', '.');
            var stem = leaf.Split('.')[0].TrimEnd().ToUpperInvariant();
            if (leaf.Length == 0 || System.Text.RegularExpressions.Regex.IsMatch(stem,
                @"^(CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|(?:COM|LPT)[0-9¹²³])$")) return "attachment";
            return leaf;
        }
        void StageFiles(IEnumerable<string> paths)
        {
            if (selected == null || page == null || page.policy == null)
                throw new IOException("Refresh the channel to check its file limits.");
            var files = SelectedFiles().Concat(paths.Select(Path.GetFullPath))
                .Distinct(StringComparer.OrdinalIgnoreCase).ToList();
            if (files.Count > page.policy.max_attachments_per_message)
                throw new ArgumentException("This host accepts up to " + page.policy.max_attachments_per_message + " files per message.");
            foreach (var path in files) {
                var info = new FileInfo(path);
                if (!info.Exists || info.Length == 0) throw new ArgumentException("Choose an existing, nonempty file.");
                if (info.Length > page.policy.max_file_bytes)
                    throw new ArgumentException(info.Name + " exceeds the " +
                        (page.policy.max_file_bytes / 1048576.0).ToString("0.##") + " MiB per-file limit.");
            }
            stagedFiles[selected.channel_id] = files;
            UpdateControls();
        }
        void BuildFileMenu()
        {
            if (membership == null || busy) return;
            string owner = membership;
            long channel = selected == null ? 0 : selected.channel_id;
            var menu = new ContextMenuStrip();
            menu.Closed += (s,e) => BeginInvoke(new Action(menu.Dispose));
            var attach = menu.Items.Add("Attach files…");
            attach.Enabled = page != null && page.policy != null;
            attach.Click += (s,e) => {
                using (var dlg = new OpenFileDialog { Title = "Attach files", Multiselect = true }) {
                    if (dlg.ShowDialog(this) != DialogResult.OK) return;
                    try { StageFiles(dlg.FileNames); } catch (Exception ex) { status.Text = ex.Message; }
                }
            };
            foreach (string file in SelectedFiles()) {
                var path = file;
                menu.Items.Add("Remove " + MenuName(Path.GetFileName(path)), null, (s,e) => {
                    stagedFiles[selected.channel_id].Remove(path); ReleaseImage(path); UpdateControls();
                });
            }
            var save = new ToolStripMenuItem("Save attachment…");
            var visible = page == null ? Enumerable.Empty<Message>() :
                page.messages.Where(m => !m.expires_at_ms.HasValue || m.expires_at_ms > page.server_time_ms + checkedPage.ElapsedMilliseconds);
            foreach (var m in visible.Reverse()) foreach (var item in m.attachments) {
                var file = item;
                var stamp = DateTimeOffset.FromUnixTimeMilliseconds(m.created_at_ms).LocalDateTime.ToString("g");
                save.DropDownItems.Add(MenuName(file.filename) + "  —  " + stamp, null, async (s,e) => {
                    using (var dlg = new SaveFileDialog { Title = "Save attachment as a new file", FileName = SafeSaveName(file.filename),
                        AddExtension = false, OverwritePrompt = false }) {
                        if (dlg.ShowDialog(this) != DialogResult.OK) return;
                        if (membership != owner) return;
                        await Act(() => FileAction(async () => {
                            await client.ExportFile(owner, channel, file.attachment_id, dlg.FileName);
                            status.Text = "Saved " + Path.GetFileName(dlg.FileName) + ".";
                        }));
                    }
                });
            }
            save.Enabled = save.DropDownItems.Count > 0;
            menu.Items.Add(save);
            foreach (var post in queuedPosts) {
                var queued = post;
                var label = queued.files.Length > 0 ? queued.files[0].name : queued.body;
                var group = new ToolStripMenuItem("Outbox" + (queued.channel == channel ? "" : " / channel " + queued.channel)
                    + " / " + MenuName(label.Length > 48 ? label.Substring(0, 48) : label)
                    + " (" + queued.state + ")");
                foreach (var draft in queued.files) {
                    var original = draft;
                    group.DropDownItems.Add("Save original: " + MenuName(original.name), null, async (s,e) => {
                        using (var dlg = new SaveFileDialog { Title = "Save queued original as a new file",
                            FileName = SafeSaveName(original.name), AddExtension = false, OverwritePrompt = false }) {
                            if (dlg.ShowDialog(this) != DialogResult.OK || membership != owner) return;
                            await Act(() => FileAction(async () => {
                                await client.ExportQueuedFile(owner, original.id, dlg.FileName);
                                status.Text = "Saved " + Path.GetFileName(dlg.FileName) + ".";
                            }));
                        }
                    });
                }
                if (queued.state != "failed") group.DropDownItems.Add("Send now", null, async (s,e) => await Act(() => FileAction(async () => {
                    queuedPosts = (await client.SendQueued(membership, queued.id)).outbox; await LoadPage();
                })));
                group.DropDownItems.Add("Discard", null, async (s,e) => {
                    if (MessageBox.Show(this, "Remove this queued message and its saved files?", "Discard message",
                        MessageBoxButtons.YesNo, MessageBoxIcon.Question) != DialogResult.Yes) return;
                    await Act(() => FileAction(async () => {
                        await client.DiscardQueued(membership, queued.id);
                        queuedPosts = await client.Outbox(membership);
                    }));
                });
                menu.Items.Add(group);
            }
            menu.Show(filesButton, new Point(0, filesButton.Height));
        }
        async Task SyncQueuedFiles()
        {
            queuedPosts = await client.Outbox(membership);
            if (queuedPosts.Any(p => p.state == "pending"))
                queuedPosts = (await client.SyncFiles(membership)).outbox;
        }
        async Task SendAttachments(string[] files)
        {
            var channel = selected.channel_id;
            compose.ReadOnly = true;
            try {
                long id = await client.QueueFiles(membership, channel, compose.Text, files);
                // QueueFiles has durably copied the originals. Retrying uses the outbox
                // item and the native receipt instead of creating a second message.
                stagedFiles.Remove(channel); foreach (var path in files) ReleaseImage(path);
                drafts.Remove(channel); compose.Clear(); before = long.MaxValue;
                queuedPosts = await client.Outbox(membership);
                try { queuedPosts = (await client.SyncFiles(membership)).outbox; }
                catch (SessionEnded) { throw; }
                catch (IOException) { status.Text = "Saved to the outbox. Noise will retry when connected."; return; }
                await LoadPage();
                var remaining = queuedPosts.FirstOrDefault(p => p.id == id);
                if (remaining != null) status.Text = "Outbox: " + remaining.state + ". Open Files to manage this message.";
            }
            finally { compose.ReadOnly = false; }
        }
    }
}
