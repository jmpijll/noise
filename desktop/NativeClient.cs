using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Security.Cryptography;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using System.Web.Script.Serialization;

namespace Noise.Desktop
{
    // Field names match the native product protocol.
    internal sealed class Member {
        public long member_id, joined_at;
        public long? role_id;
        public bool account;
        public string display_name, username, rank, avatar_hash, role_name, bio;
        public string[] roles;
        public override string ToString() { return display_name; }
    }
    internal sealed class CreatedInvite { public string url; }
    internal sealed class DirectoryReply { public Member[] members; public bool superseded, evicted_other; }
    internal sealed class ActiveSoundboard {
        public long clip_id, triggered_by;
        public string name, emoji;
        public byte track;
        public ulong generation;
    }
    internal sealed class PresenceReply {
        public long channel;
        public long[] members, voice_members;
        public Track[] tracks;
        public ActiveSoundboard soundboard;
    }
    internal sealed class VideoFormat { public int width, height, fps; }
    internal sealed class Track {
        public byte track;
        public ulong generation;
        public long member_id;
        public string kind, codec;
        public VideoFormat format;
        public string VideoSpec {
            get {
                var name=(codec ?? "").ToUpperInvariant();
                if(format==null || format.width<=0 || format.height<=0) return name;
                var size=format.fps>0 ? format.height+"p"+format.fps : format.width+"×"+format.height;
                return name.Length==0 ? size : size+" · "+name;
            }
        }
        public string audio_kind;
        public byte? game_audio_track;
        public byte? rendition_of;
        public string Label { get; set; }
        public bool Matches(Track t) { return track == t.track && generation == t.generation && member_id == t.member_id; }
    }
    internal sealed class DmChannel {
        public long channel_id, peer_id;
        public string peer_name, peer_rank, peer_avatar_hash;
    }
    internal sealed class Channel
    {
        public long channel_id;
        public string kind, name, icon_hash;
        public long? section_id;
        public bool accessible, @private;
        public bool is_dm;
        public long? peer_id;
        public override string ToString() { return (kind == "voice" ? "Voice / " : is_dm ? "@ " : "# ") + name; }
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
    internal sealed class ChannelReply { public Channel[] channels; public ChannelSection[] sections; public DmChannel[] dms; }
    internal sealed class ServerEmoji { public long emoji_id; public string name, content_type, hash, data_b64; }
    internal sealed class EmojiListReply { public ServerEmoji[] emojis; }
    internal sealed class SoundboardClip {
        public long clip_id, duration_ms;
        public long? uploaded_by;
        public string name, emoji;
        public int volume;
    }
    internal sealed class SoundboardListReply { public SoundboardClip[] clips; }
    internal sealed class SoundboardBeginReply { public long clip_id; }
    internal sealed class ServerEventDto { public string kind; public long? channel_id, member_id, clip_id; }
    internal sealed class EventsWaitReply { public ulong seq; public ServerEventDto[] events; }
    internal sealed class Attachment { public string attachment_id, filename, content_type, sha256; public long size_bytes; public bool inline; }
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
    internal sealed class ReactionSummary {
        public string emoji;
        public int count;
        public long[] member_ids;
    }
    internal sealed class Message
    {
        public long message_id, seq;
        public long? author_id, expires_at_ms, edited_at_ms, reply_to_seq;
        public long created_at_ms;
        public string body;
        public Attachment[] attachments;
        public ReactionSummary[] reactions;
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

    internal sealed class NativeClient : IDisposable
    {
        sealed class ProbeReply<T>
        {
            public long id;
            public bool ok;
            public string error;
            public T result;
        }

        sealed class ProbeSession : IDisposable
        {
            readonly string probe, membershipPath;
            readonly SemaphoreSlim gate = new SemaphoreSlim(1, 1);
            Process child;
            long nextId;
            bool disposed;

            public ProbeSession(string probe, string membershipPath)
            {
                this.probe = probe;
                this.membershipPath = membershipPath;
            }

            void EnsureStarted()
            {
                if (child != null && !child.HasExited) return;
                KillChild();
                var start = new ProcessStartInfo(probe, "session " + Quote(membershipPath)) {
                    UseShellExecute = false, CreateNoWindow = true,
                    RedirectStandardInput = true, RedirectStandardOutput = true, RedirectStandardError = true,
                    StandardOutputEncoding = Encoding.UTF8, StandardErrorEncoding = Encoding.UTF8
                };
                child = Process.Start(start);
                child.ErrorDataReceived += (s, e) => {
                    if (!String.IsNullOrWhiteSpace(e.Data)) DesktopLog.Write("rpc-err", e.Data);
                };
                child.BeginErrorReadLine();
            }

            void KillChild()
            {
                var p = child;
                child = null;
                if (p == null) return;
                try {
                    try { p.StandardInput.Close(); } catch {}
                    if (!p.HasExited) { p.Kill(); p.WaitForExit(500); }
                } catch {}
                finally { p.Dispose(); }
            }

            public async Task<T> Send<T>(string area, object command, int timeoutMs, CancellationToken ct)
            {
                await gate.WaitAsync(ct).ConfigureAwait(false);
                try {
                    if (disposed) throw new ObjectDisposedException("ProbeSession");
                    var ser = new JavaScriptSerializer { MaxJsonLength = 16 * 1024 * 1024 };
                    for (int attempt = 0; attempt < 2; attempt++) {
                        EnsureStarted();
                        long id = Interlocked.Increment(ref nextId);
                        string line = ser.Serialize(new { id, request = new { area, command } }) + "\n";
                        byte[] bytes = Encoding.UTF8.GetBytes(line);
                        try {
                            await child.StandardInput.BaseStream.WriteAsync(bytes, 0, bytes.Length, ct).ConfigureAwait(false);
                            await child.StandardInput.BaseStream.FlushAsync(ct).ConfigureAwait(false);
                            var readTask = child.StandardOutput.ReadLineAsync();
                            using (var delayCts = CancellationTokenSource.CreateLinkedTokenSource(ct)) {
                                var delayTask = Task.Delay(timeoutMs, delayCts.Token);
                                var winner = await Task.WhenAny(readTask, delayTask).ConfigureAwait(false);
                                if (winner != readTask) {
                                    KillChild();
                                    ct.ThrowIfCancellationRequested();
                                    throw new IOException("The host timed out. Check the connection and retry.");
                                }
                                delayCts.Cancel();
                            }
                            string replyLine = await readTask.ConfigureAwait(false);
                            if (replyLine == null) {
                                KillChild();
                                if (attempt == 0) continue;
                                throw new IOException("The persistent host connection closed unexpectedly.");
                            }
                            var envelope = ser.Deserialize<ProbeReply<T>>(replyLine);
                            if (envelope == null) throw new IOException("Invalid response from host.");
                            if (!envelope.ok) throw RequestError(envelope.error ?? "request failed");
                            return envelope.result;
                        } catch (IOException) {
                            KillChild();
                            if (attempt != 0 || ct.IsCancellationRequested) throw;
                        } catch (InvalidOperationException) {
                            KillChild();
                            if (attempt != 0 || ct.IsCancellationRequested) throw;
                        } finally {
                            Array.Clear(bytes, 0, bytes.Length);
                        }
                    }
                    throw new IOException("The pinned host could not complete the request. Check the membership and connection.");
                } finally {
                    gate.Release();
                }
            }

            public void Dispose()
            {
                disposed = true;
                KillChild();
                gate.Dispose();
            }
        }

        readonly string probe, profiles;
        readonly ConcurrentDictionary<string, ProbeSession> sessions = new ConcurrentDictionary<string, ProbeSession>(StringComparer.OrdinalIgnoreCase);
        static NativeClient()
        {
            // Framework's Process starts its stdin writer using the console encoding.
            // Under code page 65001 its initial flush can precede our raw bytes with a BOM.
            if (Console.InputEncoding.GetPreamble().Length != 0)
                Console.InputEncoding = new UTF8Encoding(false);
        }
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
            return Run<T>(input, timeout, null, System.Threading.CancellationToken.None, args);
        }
        Task<T> Run<T>(string input, int timeout, Stream binary, System.Threading.CancellationToken token, params string[] args)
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
                token.ThrowIfCancellationRequested();
                using (var child = Process.Start(start))
                using (token.Register(() => { try { child.Kill(); } catch (InvalidOperationException) {} }))
                {
                    var output = binary == null ? child.StandardOutput.ReadToEndAsync() : null;
                    Task read = binary == null ? (Task)output : child.StandardOutput.BaseStream.CopyToAsync(binary);
                    var error = child.StandardError.ReadToEndAsync();
                    var utf8 = Encoding.UTF8.GetBytes(input);
                    try
                    {
                        // Write UTF-8 bytes directly to avoid console codepage conversion and a BOM.
                        child.StandardInput.BaseStream.Write(utf8, 0, utf8.Length);
                        child.StandardInput.BaseStream.Close();
                        if (!child.WaitForExit(timeout))
                            throw new IOException("The host timed out. Check the connection and retry.");
                        read.GetAwaiter().GetResult();
                        token.ThrowIfCancellationRequested();
                        string response = output == null ? null : output.GetAwaiter().GetResult();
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

        ProbeSession SessionFor(string key, string path)
        {
            return sessions.GetOrAdd(key, _ => new ProbeSession(probe, path));
        }

        public void CloseSession(string path)
        {
            if (String.IsNullOrEmpty(path)) return;
            ProbeSession s;
            if (sessions.TryRemove(path, out s)) s.Dispose();
            if (sessions.TryRemove(path + "::events", out s)) s.Dispose();
        }

        public void Dispose()
        {
            foreach (var key in sessions.Keys.ToArray()) {
                ProbeSession s;
                if (sessions.TryRemove(key, out s)) s.Dispose();
            }
        }

        public async Task<T> Call<T>(string path, string area, object command)
        {
            if (!File.Exists(probe))
                throw new IOException("Place noise-probe.exe beside Noise.exe and retry.");
            bool fallback = false;
            try {
                return await SessionFor(path, path).Send<T>(area, command, 20000, CancellationToken.None).ConfigureAwait(false);
            } catch (SessionEnded) {
                throw;
            } catch (IOException ex) {
                if (!ex.Message.Contains("persistent host connection closed")) throw;
                fallback = true;
            }
            if (fallback) {
                var request = new JavaScriptSerializer().Serialize(new { area, command });
                return await Run<T>(request, "call", path).ConfigureAwait(false);
            }
            return default(T);
        }

        public Task<EventsWaitReply> WaitEvents(string path, ulong since, int timeoutMs, CancellationToken ct)
        {
            if (!File.Exists(probe))
                throw new IOException("Place noise-probe.exe beside Noise.exe and retry.");
            return SessionFor(path + "::events", path).Send<EventsWaitReply>(
                "events", new { op = "wait", since, timeout_ms = timeoutMs }, timeoutMs + 5000, ct);
        }

        public async Task<byte[]> EncodeSoundboardWav(string wavPath)
        {
            using (var ms = new MemoryStream()) {
                await Run<object>("", 120000, ms, CancellationToken.None, "audio", "encode-clip", wavPath).ConfigureAwait(false);
                return ms.ToArray();
            }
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
            Func<Task<long>> queue = () => Offline<long>(member, "queue-media", body, new[] { channel.ToString() }.Concat(paths).ToArray());
            try { return await queue(); }
            catch (CacheNotReady) { }
            await SyncFiles(member);
            return await queue();
        }
        public Task<object> FetchPreview(string member, long channel, Attachment file, Stream output, System.Threading.CancellationToken token)
        {
            return Run<object>("", 600000, output, token, "offline", DevicePath, member, "preview", channel.ToString(), file.attachment_id, file.size_bytes.ToString(), file.sha256);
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

        public Task<object> Send(string path, long channel, string id, string body, long? replyToSeq = null)
        {
            if (Encoding.UTF8.GetByteCount(body) > 32768)
                throw new ArgumentException("Messages can contain up to 32 KiB of UTF-8 text.");
            if (replyToSeq.HasValue)
                return Call<object>(path, "history", new { op = "send_message", channel_id = channel, client_message_id = id, body, reply_to_seq = replyToSeq.Value });
            return Call<object>(path, "history", new { op = "send_message", channel_id = channel, client_message_id = id, body });
        }
    }
}
