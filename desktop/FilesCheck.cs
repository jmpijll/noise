using System;
using System.IO;
using System.Linq;
using System.Threading.Tasks;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm
    {
        async Task CheckFiles(string owner, string friend)
        {
            long channel = selected.channel_id;
            string source = Path.Combine(profiles, "Generated data — 音.bin");
            string destination = Path.Combine(profiles, "Saved by guest.bin");
            byte[] generated = Enumerable.Range(0, 90001).Select(i => (byte)((i * 13 + 19) % 251)).ToArray();
            File.WriteAllBytes(source, generated);
            StageFiles(new[] { source });
            Check(send.Enabled && SelectedFiles().Length == 1, "staging an attachment-only post");
            await Act(SendMessage);
            Check(SelectedFiles().Length == 0 && queuedPosts.Length == 0, "delivering an attachment-only post");
            var history = await client.History(friend, channel, long.MaxValue);
            var file = history.messages.SelectMany(m => m.attachments).Single(f => f.filename == Path.GetFileName(source));
            await client.ExportFile(friend, channel, file.attachment_id, destination);
            Check(File.ReadAllBytes(destination).SequenceEqual(generated), "saving verified attachment bytes as another member");
            bool overwritten = true;
            try { await client.ExportFile(friend, channel, file.attachment_id, destination); }
            catch (IOException) { overwritten = false; }
            Check(!overwritten && File.ReadAllBytes(destination).SequenceEqual(generated), "protecting existing export");
            Check(SafeSaveName(@"..\bad\CON.txt") == "attachment" && SafeSaveName(@"..\image.png") == "image.png",
                "safe suggested filenames");
            long id = await client.QueueFiles(owner, channel, "Snapshot probe", new[] { source });
            File.WriteAllBytes(source, new byte[] { 1, 2, 3 });
            var original = (await client.Outbox(owner)).Single(p => p.id == id).files.Single();
            var recovered = Path.Combine(profiles, "Draft copy.bin");
            await client.ExportQueuedFile(owner, original.id, recovered);
            Check(File.ReadAllBytes(recovered).SequenceEqual(generated), "saving an outbox original");
            await client.SendQueued(owner, id);
            await client.SyncFiles(owner);
            history = await client.History(friend, channel, long.MaxValue);
            var snapshot = history.messages.Single(m => m.body == "Snapshot probe").attachments.Single();
            destination = Path.Combine(profiles, "Saved snapshot.bin");
            await client.ExportFile(friend, channel, snapshot.attachment_id, destination);
            Check(File.ReadAllBytes(destination).SequenceEqual(generated), "queued files survive source edits and retry once");
            StageFiles(new[] { source });
            using (var image = new System.Drawing.Bitmap(12, 9)) StageImage(image);
            string temp = SelectedFiles().Single(f => f.EndsWith(".png"));
            Check(File.Exists(temp), "staging a generated screenshot");
            var draftCard = draftShelf.Controls.Cast<System.Windows.Forms.Control>()
                .Single(c => c.Controls.OfType<System.Windows.Forms.Button>().Any(b => b.AccessibleName == "Remove " + Path.GetFileName(temp)));
            var draftImage = draftCard.Controls.OfType<System.Windows.Forms.PictureBox>().Single();
            for (int i = 0; i < 80 && draftImage.Image == null; i++) await Task.Delay(25);
            Check(draftImage.Image != null && draftShelf.Controls.Count == 2, "mixed draft shows its image before send");
            compose.Text = "Generated image";
            await Act(SendMessage);
            Check(!File.Exists(temp) && SelectedFiles().Length == 0, "releasing the temporary screenshot");
            history = await client.History(friend, channel, long.MaxValue);
            var batch = history.messages.Single(m => m.body == "Generated image").attachments;
            var picture = batch.Single(f => f.inline);
            Check(batch.Length == 2 && picture.content_type == "image/png", "mixed posts preserve inline image metadata");
            await previewWork;
            Check(chatPreviews[picture.attachment_id].Rtf != null && lastHistoryRtf.Contains(@"\dibitmap0\picw12\pich9") &&
                feed.Text.Contains(Path.GetFileName(temp)), "verified inline image and filename in chat");
            Check(!chatPreviews.ContainsKey(batch.Single(f => !f.inline).attachment_id), "ordinary file stays a download");
            Check(FileAtIndex(feed.Find(picture.filename, System.Windows.Forms.RichTextBoxFinds.MatchCase)).attachment_id == picture.attachment_id && FileAtIndex(0) == null,
                "attachment links resolve only in the current history page");
            bool refused = false;
            using (var buffer = new MemoryStream()) {
                try { await client.FetchPreview(owner, channel, batch.Single(f => !f.inline), buffer, System.Threading.CancellationToken.None); }
                catch (IOException) { refused = true; }
                Check(refused && buffer.Length == 0, "ordinary downloads cannot become inline previews");
            }
            using (var invalid = new MemoryStream(generated)) {
                Check(Thumbnail.Read(invalid, "image/png", 340, 220) == null, "unrecognized image signature leaves a file attachment");
            }
            Check(!Directory.EnumerateFiles(profiles, ".preview-*").Any(), "temporary image released after decoding");
        }
    }
}
