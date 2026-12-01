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
            using (var image = new System.Drawing.Bitmap(12, 9)) StageImage(image);
            string temp = SelectedFiles().Single();
            Check(File.Exists(temp), "staging a generated screenshot");
            compose.Text = "Generated image";
            await Act(SendMessage);
            Check(!File.Exists(temp) && SelectedFiles().Length == 0, "releasing the temporary screenshot");
            history = await client.History(friend, channel, long.MaxValue);
            Check(history.messages.Single(m => m.body == "Generated image").attachments.Single().inline,
                "friend received the pasted screenshot as an inline image");
        }
    }
}
