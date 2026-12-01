using System;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Security.Cryptography;
using System.Text;
using System.Threading.Tasks;
using System.Web.Script.Serialization;

namespace Noise.Desktop
{
    // Field names match the native product protocol.
    internal sealed class Member { public long member_id; public string display_name, username, rank, avatar_hash; public override string ToString() { return display_name; } }
    internal sealed class CreatedInvite { public string url; }
    internal sealed class DirectoryReply { public Member[] members; }
    internal sealed class PresenceReply { public long channel; public long[] members; public Track[] tracks; }
    internal sealed class Track {
        public byte track;
        public ulong generation;
        public long member_id;
        public string kind, codec;
        public string audio_kind;
        public byte? game_audio_track;
        public byte? rendition_of;
        public string Label { get; set; }
        public bool Matches(Track t) { return track == t.track && generation == t.generation && member_id == t.member_id; }
    }
    internal sealed class Channel
    {
        public long channel_id;
        public string kind, name, icon_hash;
        public long? section_id;
        public string RoomName { get { return name; } }
        public bool accessible, @private;
        public override string ToString() { return (kind == "voice" ? "Voice / " : "# ") + name; }
    }
    internal sealed class ChannelSection {
        public long section_id;
        public string name;
        public override string ToString() { return name; }
    }
    internal sealed class ServerRole {
        public long role_id;
        public string name;
        public long[] member_ids, channel_ids;
        public override string ToString() { return name; }
    }
    internal sealed class RolesReply { public ServerRole[] roles; }
    internal sealed class ImageReply { public string hash, rgba; }
    internal sealed class ChannelReply { public Channel[] channels; public ChannelSection[] sections; }
    internal sealed class Attachment { public string attachment_id, filename; public long size_bytes; public bool inline; }
    internal sealed class AttachmentPolicy { public int max_attachments_per_message; public long max_file_bytes; }
    internal sealed class QueuedFile { public long id, size; public string name; }
    internal sealed class QueuedPost {
        public long id, channel;
        public string state, body, reason;
        public QueuedFile[] files;
    }
    internal sealed class FileSync { public QueuedPost[] outbox; }
    internal sealed class CacheNotReady : IOException {
        public CacheNotReady() : base("Connect to the host to check access to this channel.") {}
    }
    internal sealed class Message
    {
        public long? author_id, expires_at_ms;
        public long created_at_ms;
        public string body;
        public Attachment[] attachments;
    }
    internal sealed class Page
    {
        public Message[] messages;
        public bool has_more;
        public long? next_before_seq;
        public long server_time_ms;
        public AttachmentPolicy policy;
    }

    internal sealed class SessionEnded : IOException
    {
        public SessionEnded() : base("Your membership session has ended. Sign in again.") {}
    }

    internal sealed class NativeClient
    {
        readonly string probe, profiles;
        public NativeClient(string probe, string profiles)
        {
            this.probe = Path.GetFullPath(probe);
            this.profiles = profiles;
        }

        // Quote one Windows argv value, including embedded quotes and final backslashes.
        internal static string Quote(string value)
        {
            var result = new StringBuilder("\"");
            int slashes = 0;
            foreach (char ch in value)
            {
                if (ch == '\\') { slashes++; continue; }
                if (ch == '"') result.Append('\\', slashes * 2 + 1);
                else result.Append('\\', slashes);
                result.Append(ch);
                slashes = 0;
            }
            return result.Append('\\', slashes * 2).Append('"').ToString();
        }

        Task<T> Run<T>(string input, params string[] args)
        {
            return Run<T>(input, 20000, args);
        }

        Task<T> Run<T>(string input, int timeout, params string[] args)
        {
            return Task.Run(() =>
            {
                if (!File.Exists(probe))
                    throw new IOException("Place noise-probe.exe beside Noise.exe and retry.");
                var start = new ProcessStartInfo(probe, String.Join(" ", args.Select(Quote))) {
                    UseShellExecute = false, CreateNoWindow = true,
                    RedirectStandardInput = true, RedirectStandardOutput = true, RedirectStandardError = true,
                    StandardOutputEncoding = Encoding.UTF8, StandardErrorEncoding = Encoding.UTF8
                };
                using (var child = Process.Start(start))
                {
                    var output = child.StandardOutput.ReadToEndAsync();
                    var error = child.StandardError.ReadToEndAsync();
                    var utf8 = Encoding.UTF8.GetBytes(input);
                    try
                    {
                        // Write UTF-8 bytes directly to avoid console codepage conversion and a BOM.
                        child.StandardInput.BaseStream.Write(utf8, 0, utf8.Length);
                        child.StandardInput.BaseStream.Close();
                        if (!child.WaitForExit(timeout))
                            throw new IOException("The host timed out. Check the connection and retry.");
                        string response = output.GetAwaiter().GetResult();
                        string detail = error.GetAwaiter().GetResult();
                        if (child.ExitCode != 0) throw RequestError(detail);
                        return String.IsNullOrWhiteSpace(response) ? default(T) :
                            new JavaScriptSerializer { MaxJsonLength = 16 * 1024 * 1024 }.Deserialize<T>(response);
                    }
                    finally
                    {
                        Array.Clear(utf8, 0, utf8.Length);
                        if (!child.HasExited) { try { child.Kill(); } catch (InvalidOperationException) {} }
                    }
                }
            });
        }

        // Subprocess output may include credentials. Only show known, local descriptions.
        static IOException RequestError(string detail)
        {
            if (detail.Contains("unknown device session") || detail.Contains("offline access unavailable")) return new CacheNotReady();
            if (detail.Contains("last known host limit")) return new IOException("An attachment exceeds this host's file size limit.");
            if (detail.Contains("Query returned no rows")) return new IOException("The file has expired or its verified bytes are unavailable.");
            if (detail.Contains("integrity check failed")) return new IOException("The file failed its integrity check.");
            if (detail.Contains("os error 80") || detail.Contains("os error 183")) return new IOException("Choose a new filename; a file already exists there.");
            if (detail.Contains("unauthenticated") || detail.Contains("member_removed"))
                return new SessionEnded();
            if (detail.Contains("invalid_credentials")) return new IOException("Check your username and password.");
            if (detail.Contains("forbidden")) return new IOException("Your membership does not have permission for this action.");
            if (detail.Contains("invalid_input")) return new IOException("Check the name or selected image and try again.");
            if (detail.Contains("conflict:")) return new IOException("That name is already in use.");
            if (detail.Contains("not_found")) return new IOException("This item no longer exists. Refresh and try again.");
            if (detail.Contains("rate_limited")) return new IOException("Too many attempts. Try again shortly.");
            if (detail.Contains("invite")) return new IOException("Check the invite link and whether it is still valid.");
            return new IOException("The pinned host could not complete the request. Check the membership and connection.");
        }

        public async Task<string> Join(string invite, string name)
        {
            if (String.IsNullOrWhiteSpace(invite) || String.IsNullOrWhiteSpace(name))
                throw new ArgumentException("Enter an invite and your display name.");
            invite = invite.Trim();
            Directory.CreateDirectory(profiles);
            string hash;
            using (var sha = SHA256.Create())
                hash = BitConverter.ToString(sha.ComputeHash(Encoding.UTF8.GetBytes(invite))).Replace("-", "");
            // Retry an interrupted redemption with the same locally generated join secret.
            string path = Path.Combine(profiles, "join-" + hash + ".json");
            await Run<object>(invite, "join", path, name.Trim());
            return path;
        }

        public async Task<string> SignIn(string known, string name, string password)
        {
            if (!File.Exists(known) || String.IsNullOrWhiteSpace(name) || password.Length == 0)
                throw new ArgumentException("Select a membership on this host and enter your account details.");
            Directory.CreateDirectory(profiles);
            string path = Path.Combine(profiles, "account-" + Guid.NewGuid().ToString("N") + ".json");
            await Run<object>(password, "sign-in", known, path, name.Trim());
            return path;
        }

        public Task<T> Call<T>(string path, string area, object command)
        {
            var request = new JavaScriptSerializer().Serialize(new { area, command });
            return Run<T>(request, "call", path);
        }

        public async Task<string> CreateInvite(string path, DateTimeOffset expires, int uses)
        {
            if (expires <= DateTimeOffset.Now || uses < 1)
                throw new ArgumentException("Choose a future expiry and at least one use.");
            var result = await Call<CreatedInvite>(path, "account", new {
                op = "create_invite", expires_at = expires.ToUnixTimeSeconds(), max_uses = uses });
            if (result == null || String.IsNullOrEmpty(result.url))
                throw new IOException("The host did not return an invitation.");
            return result.url;
        }

        public Task<Page> History(string path, long channel, long before)
        {
            return Call<Page>(path, "history", new { op = "sync", channel_id = channel, before_seq = before, limit = 50 });
        }

        string DevicePath { get { return Path.Combine(profiles, "device.db"); } }
        Task<T> Offline<T>(string membership, string command, string input, params string[] args)
        {
            Directory.CreateDirectory(profiles);
            return Run<T>(input, 600000, new[] { "offline", DevicePath, membership, command }.Concat(args).ToArray());
        }
        public Task<FileSync> SyncFiles(string member)
        {
            return Offline<FileSync>(member, "sync", "");
        }
        public Task<AudioDevice[]> AudioDevices() { return Run<AudioDevice[]>("", "audio", "devices"); }
        public async Task<QueuedPost[]> Outbox(string member)
        {
            if (!File.Exists(DevicePath)) return new QueuedPost[0];
            try { return await Offline<QueuedPost[]>(member, "outbox", ""); }
            catch (CacheNotReady) { return new QueuedPost[0]; }
        }
        public async Task<long> QueueFiles(string member, long channel, string body, string[] paths)
        {
            if (paths.Length == 0) throw new ArgumentException("Select a file to attach.");
            if (Encoding.UTF8.GetByteCount(body) > 32768) throw new ArgumentException("Messages can contain up to 32 KiB of UTF-8 text.");
            string mime = null;
            if (paths.Length == 1) switch (Path.GetExtension(paths[0]).ToLowerInvariant()) {
                case ".png": mime = "image/png"; break;
                case ".jpg": case ".jpeg": mime = "image/jpeg"; break;
                case ".gif": mime = "image/gif"; break;
                case ".webp": mime = "image/webp"; break;
                case ".avif": mime = "image/avif"; break;
            }
            Func<Task<long>> queue = () => mime == null
                ? Offline<long>(member, "queue", body, new[] { channel.ToString() }.Concat(paths).ToArray())
                : Offline<long>(member, "queue-image", body, channel.ToString(), mime, paths[0]);
            try { return await queue(); }
            catch (CacheNotReady) { }
            await SyncFiles(member);
            return await queue();
        }
        public async Task ExportFile(string member, long channel, string attachment, string destination)
        {
            if (File.Exists(destination)) throw new IOException("Choose a new filename; a file already exists there.");
            await SyncFiles(member);
            await Offline<object>(member, "save-file", "", channel.ToString(), attachment, destination);
        }
        public Task<FileSync> SendQueued(string member, long id)
        {
            return Offline<FileSync>(member, "send", "", id.ToString());
        }
        public Task<object> DiscardQueued(string member, long id)
        {
            return Offline<object>(member, "discard", "", id.ToString());
        }
        public Task<object> ExportQueuedFile(string member, long id, string destination)
        {
            if (File.Exists(destination)) throw new IOException("Choose a new filename; a file already exists there.");
            return Offline<object>(member, "save-draft", "", id.ToString(), destination);
        }

        public Task<object> Send(string path, long channel, string id, string body)
        {
            if (Encoding.UTF8.GetByteCount(body) > 32768)
                throw new ArgumentException("Messages can contain up to 32 KiB of UTF-8 text.");
            return Call<object>(path, "history", new { op = "send_message", channel_id = channel, client_message_id = id, body });
        }
    }
}
