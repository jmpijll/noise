using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Text;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm : Form
    {
        readonly NativeClient client;
        readonly string profiles, recent;
        readonly TabControl entry = new TabControl();
        readonly SplitContainer chat = Divider("Channel pane width"), centerAndRoom = Divider("Room pane width");
        readonly Label status = LabelFor("Select a membership or join with a native invite.");
        readonly Label identity = LabelFor("");
        readonly Label heading = LabelFor("");
        readonly ListBox channels = new ListBox();
        readonly ComboBox voiceRooms = new ComboBox { DropDownStyle = ComboBoxStyle.DropDownList, Dock = DockStyle.Top,
            AccessibleName = "Voice room", DisplayMember = "RoomName" };
        readonly ListBox people = new ListBox { Dock = DockStyle.Fill, IntegralHeight = false, AccessibleName = "People in the selected voice room" };
        readonly Label roomCount = LabelFor("");
        readonly CheckedListBox streams = new CheckedListBox { Dock = DockStyle.Fill, IntegralHeight = false, CheckOnClick = true,
            AccessibleName = "Select up to two live video streams", DisplayMember = "Label", BorderStyle = BorderStyle.None };
        readonly Button watch = ButtonFor("Watch"), stopWatch = ButtonFor("Stop watching");
        readonly Label playbackStatus = LabelFor("");
        readonly string playerPath;
        Process player;
        bool settingStreams;
        readonly RichTextBox feed = new RichTextBox();
        readonly TextBox compose = new TextBox(), memberFile = new TextBox(), knownFile = new TextBox();
        readonly TextBox invite = new TextBox(), display = new TextBox(), username = new TextBox(), password = new TextBox();
        readonly Button older = ButtonFor("Older"), latest = ButtonFor("Latest"), send = ButtonFor("Send");
        readonly Button disconnect = ButtonFor("Disconnect");
        readonly Button inviteFriend = ButtonFor("Invite a friend");
        readonly Timer timer = new Timer { Interval = 1000 };
        readonly Stopwatch checkedPage = new Stopwatch(), sinceRefresh = new Stopwatch();
        readonly Dictionary<long, Draft> drafts = new Dictionary<long, Draft>();
        Dictionary<long, string> members = new Dictionary<long, string>();
        string membership;
        Channel selected;
        Page page;
        long before = long.MaxValue;
        bool busy, binding;

        sealed class Draft
        {
            public string Body = "", Id = Guid.NewGuid().ToString("N");
        }

        public ChatForm(string probe, string profiles, string playerPath = null)
        {
            this.profiles = profiles;
            this.playerPath = playerPath ?? probe;
            this.recent = Path.Combine(profiles, "recent.txt");
            client = new NativeClient(probe, profiles);
            AutoScaleMode = AutoScaleMode.Font;
            Font = new Font("Segoe UI", 10f);
            Text = "Noise";
            MinimumSize = new Size(820, 480);
            ClientSize = new Size(1120, 680);
            StartPosition = FormStartPosition.CenterScreen;
            var root = Grid(1, 3);
            root.Margin = Padding.Empty;
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 55));
            root.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            root.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            root.Controls.Add(BuildHeader(), 0, 0);
            var surface = new Panel { Dock = DockStyle.Fill, Margin = Padding.Empty };
            surface.Controls.Add(entry); surface.Controls.Add(chat);
            root.Controls.Add(surface, 0, 1);
            root.Controls.Add(status, 0, 2);
            Controls.Add(root);
            BuildEntry();
            BuildChat();
            inviteFriend.Visible = false;
            inviteFriend.Click += (s,e) => InviteFriend();
            chat.Hide();
            LoadAppearance();
            try
            {
                if (File.Exists(recent)) memberFile.Text = knownFile.Text = File.ReadAllText(recent);
            }
            catch (IOException) {}
            catch (UnauthorizedAccessException) {}
            timer.Tick += async (s, e) => {
                if (membership == null) return;
                if (page != null && page.messages.Any(m => m.expires_at_ms.HasValue)) RenderPage();
                if (!busy && sinceRefresh.ElapsedMilliseconds >= (voiceConnected || screenShare != null ? 2500 : 10000))
                    await Act(() => RefreshHost());
            };
            Shown += (s, e) => { LayoutPanes(false); timer.Start(); };
            FormClosed += (s, e) => { timer.Dispose(); EndRoomMedia(); StopPlayer(); };
        }

        static TableLayoutPanel Grid(int cols, int rows)
        {
            return new TableLayoutPanel { ColumnCount = cols, RowCount = rows, Dock = DockStyle.Fill };
        }
        static SplitContainer Divider(string label)
        {
            return new SplitContainer { Dock = DockStyle.Fill, Margin = Padding.Empty,
                AccessibleName = label, Size = new Size(760, 500), SplitterWidth = 5, Tag = "line" };
        }
        void LayoutPanes(bool equal)
        {
            if (chat.Width < 600) return;
            int space = chat.Width - chat.SplitterWidth - centerAndRoom.SplitterWidth;
            int sideWidth = Math.Max(chat.Panel1MinSize, (int)(space * (equal ? 1.0 / 3 : .20)));
            int roomWidth = Math.Max(centerAndRoom.Panel2MinSize, (int)(space * (equal ? 1.0 / 3 : .24)));
            chat.SplitterDistance = Math.Min(chat.Width - chat.Panel2MinSize - chat.SplitterWidth, sideWidth);
            centerAndRoom.SplitterDistance = Math.Max(centerAndRoom.Panel1MinSize, centerAndRoom.Width - roomWidth - centerAndRoom.SplitterWidth);
        }
        static Label LabelFor(string text)
        {
            return new Label { Text = text, AutoSize = true, UseMnemonic = false,
                Anchor = AnchorStyles.Left, Margin = new Padding(4, 6, 4, 6) };
        }
        static Button ButtonFor(string text)
        {
            return new Button { Text = text, AutoSize = true, AutoSizeMode = AutoSizeMode.GrowAndShrink,
                Padding = new Padding(6, 2, 6, 2), UseVisualStyleBackColor = true };
        }

        void BuildEntry()
        {
            entry.Dock = DockStyle.Fill;
            var open = EntryTab("Saved membership");
            AddField(open, "Membership file", memberFile, true);
            AddAction(open, "Connect", () => OpenMember(memberFile.Text));
            var join = EntryTab("Join with invite");
            invite.UseSystemPasswordChar = true;
            AddField(join, "Native invite link", invite, false);
            AddField(join, "Display name", display, false);
            AddAction(join, "Join host", JoinHost);
            var login = EntryTab("Account sign-in");
            AddField(login, "Membership file for this host", knownFile, true);
            AddField(login, "Username", username, false);
            password.UseSystemPasswordChar = true;
            AddField(login, "Password", password, false);
            AddAction(login, "Sign in", SignInAccount);
        }
        async Task JoinHost()
        {
            string path = await client.Join(invite.Text, display.Text);
            invite.Clear(); memberFile.Text = path;
            await OpenMember(path);
        }
        async Task SignInAccount()
        {
            string path;
            try { path = await client.SignIn(knownFile.Text, username.Text, password.Text); }
            finally { password.Clear(); }
            memberFile.Text = path;
            await OpenMember(path);
        }
        TableLayoutPanel EntryTab(string title)
        {
            var tab = new TabPage(title) { Padding = new Padding(16), UseVisualStyleBackColor = true };
            var grid = Grid(3, 0);
            grid.Dock = DockStyle.Top;
            grid.AutoSize = true;
            grid.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            grid.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            grid.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            tab.Controls.Add(grid);
            entry.TabPages.Add(tab);
            return grid;
        }
        void AddField(TableLayoutPanel grid, string caption, TextBox field, bool browse)
        {
            int row = grid.RowCount++;
            grid.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            grid.Controls.Add(LabelFor(caption), 0, row);
            field.AccessibleName = caption;
            field.Anchor = AnchorStyles.Left | AnchorStyles.Right;
            grid.Controls.Add(field, 1, row);
            if (!browse) { grid.SetColumnSpan(field, 2); return; }
            var button = ButtonFor("Browse...");
            button.Click += (s, e) => {
                using (var dlg = new OpenFileDialog { Filter = "Noise membership (*.json)|*.json|All files (*.*)|*.*",
                    InitialDirectory = Directory.Exists(profiles) ? profiles : null })
                    if (dlg.ShowDialog(this) == DialogResult.OK) field.Text = dlg.FileName;
            };
            grid.Controls.Add(button, 2, row);
        }
        void AddAction(TableLayoutPanel grid, string text, Func<Task> action)
        {
            var button = ButtonFor(text);
            button.Click += async (s, e) => await Act(action);
            int row = grid.RowCount++;
            grid.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            grid.Controls.Add(button, 1, row);
        }

        void BuildChat()
        {
            chat.Panel1MinSize = 120; chat.Panel2MinSize = 500;
            centerAndRoom.Panel1MinSize = 320; centerAndRoom.Panel2MinSize = 150;
            var conversation = Grid(1, 3);
            conversation.Padding = new Padding(12, 8, 12, 12);
            conversation.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            conversation.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            conversation.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            chat.Panel2.Controls.Add(centerAndRoom);
            centerAndRoom.Panel1.Controls.Add(conversation);
            var side = Grid(1, 3);
            side.Tag = "rail"; side.Padding = new Padding(10, 8, 10, 8);
            side.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            side.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            side.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            side.Controls.Add(LabelFor("Text channels"), 0, 0);
            channels.Dock = DockStyle.Fill;
            channels.IntegralHeight = false;
            channels.AccessibleName = "Text channels";
            side.Controls.Add(channels, 0, 1);
            side.Controls.Add(identity, 0, 2);
            chat.Panel1.Controls.Add(side);
            var room = Grid(1, 9);
            room.Tag = "rail"; room.Padding = new Padding(12, 8, 12, 8);
            for (int i = 0; i < 3; i++) room.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            room.RowStyles.Add(new RowStyle(SizeType.Percent, 50));
            room.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            room.RowStyles.Add(new RowStyle(SizeType.Percent, 50));
            room.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            room.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            room.Controls.Add(LabelFor("Voice room"), 0, 0);
            room.Controls.Add(voiceRooms, 0, 1); room.Controls.Add(roomCount, 0, 2); room.Controls.Add(people, 0, 3);
            room.Controls.Add(LabelFor("Live streams"), 0, 4); room.Controls.Add(streams, 0, 5);
            var watchActions = new FlowLayoutPanel { Dock = DockStyle.Fill, AutoSize = true, Margin = Padding.Empty };
            watchActions.Controls.Add(watch); watchActions.Controls.Add(stopWatch); room.Controls.Add(watchActions, 0, 6);
            room.Controls.Add(playbackStatus, 0, 7); stopWatch.Visible = false;
            BuildRoomMedia(room);
            streams.ItemCheck += (s,e) => {
                if (settingStreams) return;
                bool adding = e.NewValue == CheckState.Checked;
                if (adding && streams.CheckedItems.Count >= 2) { e.NewValue = CheckState.Unchecked; return; }
                watch.Enabled = !busy && (adding || streams.CheckedItems.Count > 1);
            };
            watch.Click += async (s,e) => await Act(StartWatch);
            stopWatch.Click += (s,e) => { StopPlayer(); playbackStatus.Text = "Stopped."; };
            centerAndRoom.Panel2.Controls.Add(room);
            var bar = Grid(3, 1);
            bar.AutoSize = true;
            bar.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            for (int i = 1; i < 3; i++) bar.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            bar.Controls.Add(heading, 0, 0); bar.Controls.Add(older, 1, 0);
            bar.Controls.Add(latest, 2, 0);
            heading.Font = new Font(Font.FontFamily, 13f, FontStyle.Bold);
            heading.AutoSize = false; heading.AutoEllipsis = true; heading.Dock = DockStyle.Fill;
            heading.TextAlign = ContentAlignment.MiddleLeft;
            conversation.Controls.Add(bar, 0, 0);
            feed.Dock = DockStyle.Fill; feed.ReadOnly = true; feed.DetectUrls = false;
            feed.BackColor = SystemColors.Window; feed.AccessibleName = "Channel history";
            feed.BorderStyle = channels.BorderStyle = people.BorderStyle = BorderStyle.None;
            conversation.Controls.Add(feed, 0, 1);
            var editor = Grid(3, 1);
            editor.AutoSize = true;
            editor.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            editor.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            editor.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            compose.Multiline = true; compose.Height = 54; compose.Dock = DockStyle.Fill;
            compose.ScrollBars = ScrollBars.Vertical; compose.AccessibleName = "Message";
            compose.MaxLength = 32768;
            editor.Controls.Add(compose, 0, 0); editor.Controls.Add(filesButton, 1, 0); editor.Controls.Add(send, 2, 0);
            filesButton.Click += (s,e) => BuildFileMenu();
            SetupFileInput();
            conversation.Controls.Add(editor, 0, 2);
            voiceRooms.SelectedIndexChanged += async (s, e) => {
                if (!binding && !busy) { ClearRoom(); await Act(LoadRoom); }
            };
            channels.SelectedIndexChanged += async (s, e) => {
                if (binding || busy) return;
                SelectChannel(channels.SelectedItem as Channel);
                await Act(() => LoadPage());
            };
            older.Click += async (s, e) => {
                if (page == null || !page.next_before_seq.HasValue) return;
                before = page.next_before_seq.Value;
                await Act(() => LoadPage());
            };
            latest.Click += async (s, e) => { before = long.MaxValue; await Act(() => RefreshHost()); };
            send.Click += async (s, e) => await Act(() => SendMessage());
            compose.KeyDown += async (s, e) => {
                if (e.KeyCode == Keys.Enter && !e.Shift) {
                    e.SuppressKeyPress = true;
                    if (send.Enabled) await Act(() => SendMessage());
                }
            };
            compose.TextChanged += (s, e) => UpdateControls();
            disconnect.Click += (s, e) => CloseMember();
        }

        async Task Act(Func<Task> action)
        {
            if (busy) return;
            busy = true;
            UpdateControls();
            try { await action(); }
            catch (Exception ex)
            {
                if (IsDisposed) return;
                if (ex is SessionEnded) CloseMember();
                else { ClearPage(); ClearRoom(); }
                status.Text = ex is IOException || ex is ArgumentException ? ex.Message : "Could not read the host response or membership.";
            }
            finally
            {
                busy = false; sinceRefresh.Restart();
                if (!IsDisposed) UpdateControls();
            }
        }
        void UpdateControls()
        {
            RefreshMediaButtons();
            entry.Enabled = channels.Enabled = latest.Enabled = disconnect.Enabled = !busy;
            voiceRooms.Enabled = !busy && voiceRooms.Items.Count != 0;
            watch.Enabled = !busy && streams.CheckedItems.Count >= 1 && streams.CheckedItems.Count <= 2;
            streams.Enabled = !busy;
            compose.Enabled = selected != null;
            send.Enabled = !busy && selected != null && (!String.IsNullOrWhiteSpace(compose.Text) || SelectedFiles().Length > 0);
            UpdateFileControls();
            older.Enabled = !busy && page != null && page.has_more && page.next_before_seq.HasValue;
        }
        void InviteFriend()
        {
            if (membership == null || busy) return;
            var issuingMember = membership;
            using (var dialog = new Form { Text = "Invite a friend", Font = Font, ClientSize = new Size(440, 205),
                StartPosition = FormStartPosition.CenterParent, FormBorderStyle = FormBorderStyle.FixedDialog,
                MaximizeBox = false, MinimizeBox = false, ShowInTaskbar = false }) {
                var grid = Grid(2, 5);
                grid.Padding = new Padding(12);
                grid.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
                grid.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
                var expiry = new DateTimePicker { Format = DateTimePickerFormat.Custom, CustomFormat = "yyyy-MM-dd HH:mm",
                    Value = DateTime.Now.AddDays(1), AccessibleName = "Invite expiry", Dock = DockStyle.Fill };
                var uses = new NumericUpDown { Minimum = 1, Maximum = 10000, Value = 1, AccessibleName = "Maximum uses" };
                var link = new TextBox { ReadOnly = true, Dock = DockStyle.Fill, AccessibleName = "Native invite link" };
                var note = LabelFor("");
                var create = ButtonFor("Create link");
                var copy = ButtonFor("Copy link"); copy.Enabled = false;
                var actions = new FlowLayoutPanel { Dock = DockStyle.Fill, AutoSize = true };
                actions.Controls.Add(create); actions.Controls.Add(copy);
                grid.Controls.Add(LabelFor("Expires"), 0, 0); grid.Controls.Add(expiry, 1, 0);
                grid.Controls.Add(LabelFor("Maximum uses"), 0, 1); grid.Controls.Add(uses, 1, 1);
                grid.Controls.Add(actions, 1, 2);
                grid.Controls.Add(link, 0, 3); grid.SetColumnSpan(link, 2);
                grid.Controls.Add(note, 0, 4); grid.SetColumnSpan(note, 2);
                dialog.Controls.Add(grid); dialog.AcceptButton = create; PaintControls(dialog, palette.Canvas);
                create.Click += async (s,e) => {
                    create.Enabled = expiry.Enabled = uses.Enabled = false;
                    try {
                        string value = await client.CreateInvite(issuingMember, new DateTimeOffset(expiry.Value), (int)uses.Value);
                        if (dialog.IsDisposed || membership != issuingMember) return;
                        link.Text = value; copy.Enabled = true; link.Focus(); link.SelectAll();
                    } catch (Exception ex) {
                        if (dialog.IsDisposed) return;
                        if (ex is SessionEnded) { dialog.Close(); CloseMember(); return; }
                        note.Text = ex is IOException || ex is ArgumentException ? ex.Message : "Could not create an invite.";
                        create.Enabled = expiry.Enabled = uses.Enabled = true;
                    }
                };
                copy.Click += (s,e) => {
                    try { Clipboard.SetText(link.Text); note.Text = "Copied."; }
                    catch (System.Runtime.InteropServices.ExternalException) {
                        link.Focus(); link.SelectAll(); note.Text = "Press Ctrl+C to copy.";
                    }
                };
                dialog.ShowDialog(this);
            }
        }
        async Task OpenMember(string path)
        {
            if (!File.Exists(path)) throw new ArgumentException("Select an existing membership file.");
            var me = await client.Call<Member>(path, "account", new { op = "whoami" });
            membership = Path.GetFullPath(path);
            identity.Text = me.display_name;
            ownMemberId = me.member_id;
            inviteFriend.Visible = me.rank == "owner" || !String.IsNullOrEmpty(me.username);
            memberFile.Text = knownFile.Text = membership;
            entry.Hide(); chat.Show(); disconnect.Visible = true; LayoutPanes(false);
            try { Directory.CreateDirectory(profiles); File.WriteAllText(recent, membership); }
            catch (IOException) {}
            catch (UnauthorizedAccessException) {}
            await RefreshHost();
        }
        void CloseMember()
        {
            membership = null; selected = null; drafts.Clear(); members.Clear(); ClearFiles();
            binding = true; channels.Items.Clear(); voiceRooms.Items.Clear(); binding = false; ClearRoom();
            ClearPage(); compose.Clear(); identity.Text = heading.Text = "";
            chat.Hide(); disconnect.Visible = inviteFriend.Visible = false; entry.Show(); entry.SelectedIndex = 0;
            status.Text = "Disconnected. Your membership is saved.";
        }
        void SaveDraft()
        {
            if (selected == null) return;
            Draft draft;
            if (!drafts.TryGetValue(selected.channel_id, out draft) || draft.Body != compose.Text)
                drafts[selected.channel_id] = new Draft { Body = compose.Text };
        }
        void SelectChannel(Channel next)
        {
            if (next != null && selected != null && next.channel_id == selected.channel_id) {
                selected = next; heading.Text = next.ToString(); return;
            }
            SaveDraft(); selected = next; before = long.MaxValue; ClearPage();
            heading.Text = next == null ? "No text channels" : next.ToString();
            Draft draft;
            compose.Text = next != null && drafts.TryGetValue(next.channel_id, out draft) ? draft.Body : "";
        }
        async Task RefreshHost()
        {
            var listing = await client.Call<ChannelReply>(membership, "account", new { op = "list_channels" });
            var accessible = listing.channels.Where(c => c.kind == "text" && c.accessible).ToArray();
            var next = accessible.FirstOrDefault(c => selected != null && c.channel_id == selected.channel_id)
                       ?? accessible.FirstOrDefault();
            var rooms = listing.channels.Where(c => c.kind == "voice" && c.accessible).ToArray();
            var prior = voiceRooms.SelectedItem as Channel;
            var room = rooms.FirstOrDefault(c => prior != null && c.channel_id == prior.channel_id) ?? rooms.FirstOrDefault();
            binding = true;
            try {
                channels.BeginUpdate();
                channels.Items.Clear(); channels.Items.AddRange(accessible); channels.SelectedItem = next;
                SelectChannel(next);
                if (prior == null || room == null || prior.channel_id != room.channel_id) ClearRoom();
                voiceRooms.Items.Clear(); voiceRooms.Items.AddRange(rooms); voiceRooms.SelectedItem = room;
            }
            finally { channels.EndUpdate(); binding = false; }
            var names = await client.Call<DirectoryReply>(membership, "account", new { op = "list_members" });
            members = names.members.ToDictionary(m => m.member_id, m => m.display_name);
            await SyncQueuedFiles();
            await LoadPage();
            await LoadRoom();
        }
        void ClearRoom() {
            EndRoomMedia();
            StopPlayer(); people.Items.Clear(); streams.Items.Clear();
            roomCount.Text = playbackStatus.Text = ""; watch.Enabled = false;
        }
        async Task LoadRoom()
        {
            var room = voiceRooms.SelectedItem as Channel;
            if (room == null) { ClearRoom(); roomCount.Text = "No accessible voice rooms."; return; }
            try {
                var live = await client.Call<PresenceReply>(membership, "presence", new { channel = room.channel_id });
                if (live.channel != room.channel_id || live.members == null) throw new IOException("Presence unavailable.");
                var names = live.members.Select(id => members.ContainsKey(id) ? members[id] : "Member #" + id).ToArray();
                people.BeginUpdate();
                try { people.Items.Clear(); people.Items.AddRange(names); }
                finally { people.EndUpdate(); }
                roomCount.Text = names.Length == 0 ? "Nobody in voice" : names.Length + " in voice";
                SetStreams(live.tracks);
                MediaPresence(live.tracks);
            }
            catch (SessionEnded) { throw; }
            catch (IOException) { ClearRoom(); roomCount.Text = "Presence unavailable."; }
        }
        void SetStreams(Track[] tracks)
        {
            var previous = streams.CheckedItems.Cast<Track>().ToArray();
            var videos = tracks.Where(t => t.kind == "video" && t.rendition_of == null && (t.codec == "av1" || t.codec == "vp8"))
                .OrderBy(t => t.track).ToArray();
            streams.BeginUpdate(); settingStreams = true;
            try {
                streams.Items.Clear();
                foreach (var t in videos) {
                    string name = members.ContainsKey(t.member_id) ? members[t.member_id] : "Member #" + t.member_id;
                    t.Label = name + " / " + t.codec.ToUpperInvariant() + " / " + t.track;
                    streams.Items.Add(t, previous.Any(t.Matches));
                }
            }
            finally { settingStreams = false; streams.EndUpdate(); }
        }
        async Task StartWatch()
        {
            var room = voiceRooms.SelectedItem as Channel;
            var chosen = streams.CheckedItems.Cast<Track>().ToArray();
            if (room == null || chosen.Length < 1 || chosen.Length > 2) return;
            await LoadRoom();
            if (!chosen.All(t => streams.Items.Cast<Track>().Any(t.Matches))) {
                playbackStatus.Text = "The selected stream has ended."; return;
            }
            StopPlayer();
            var args = new[] { "watch", membership, room.channel_id.ToString(), String.Join(",", chosen.Select(t => t.track)),
                "--generations", String.Join(",", chosen.Select(t => t.generation)) };
            var start = new ProcessStartInfo(playerPath, String.Join(" ", args.Select(NativeClient.Quote))) {
                UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true
            };
            var opened = Process.Start(start); player = opened;
            watchedSources = chosen;
            RefreshGameChoices();
            opened.EnableRaisingEvents = true;
            opened.Exited += (s,e) => {
                if (!IsDisposed && IsHandleCreated) {
                    try { BeginInvoke(new Action(() => PlayerExited(opened))); } catch (InvalidOperationException) {}
                }
            };
            opened.BeginOutputReadLine(); opened.BeginErrorReadLine();
            playbackStatus.Text = "Viewer started."; stopWatch.Visible = true;
            if (opened.HasExited) PlayerExited(opened);
        }
        void PlayerExited(Process exited)
        {
            if (player != exited) return;
            ClearGameChoice();
            playbackStatus.Text = exited.ExitCode == 0 ? "Viewer closed." : "Viewer unavailable. Check the stream and NVIDIA video support.";
            player = null; stopWatch.Visible = false; exited.Dispose();
        }
        void StopPlayer()
        {
            var active = player; player = null; stopWatch.Visible = false;
            ClearGameChoice();
            if (active == null) return;
            try {
                if (!active.HasExited) { active.Kill(); active.WaitForExit(1500); }
            }
            catch (InvalidOperationException) {}
            finally { active.Dispose(); }
        }
        void ClearPage() { page = null; checkedPage.Reset(); feed.Clear(); }
        async Task LoadPage()
        {
            if (selected != null) {
                page = await client.History(membership, selected.channel_id, before);
                checkedPage.Restart(); RenderPage();
            }
            status.Text = (before == long.MaxValue ? "Latest messages" : "Earlier messages") + "   |   Updated " + DateTime.Now.ToShortTimeString();
        }
        void RenderPage()
        {
            var body = new StringBuilder();
            foreach (var m in page.messages) {
                if (m.expires_at_ms <= page.server_time_ms + checkedPage.ElapsedMilliseconds) continue;
                string name;
                if (!m.author_id.HasValue || !members.TryGetValue(m.author_id.Value, out name)) name = "Former member";
                var created = DateTimeOffset.FromUnixTimeMilliseconds(m.created_at_ms).LocalDateTime;
                body.Append(name).Append("   ").AppendLine(created.ToString("g"));
                body.AppendLine(m.body);
                foreach (var file in m.attachments) body.Append("File: ").AppendLine(file.filename);
                body.AppendLine();
            }
            string text = body.Length == 0 ? "No messages on this page." : body.ToString().TrimEnd('\r', '\n');
            // RichTextBox normalizes CRLF to LF when text is read back.
            text = text.Replace("\r\n", "\n");
            if (feed.Text == text) return;
            feed.Text = text; feed.SelectionStart = before == long.MaxValue ? feed.TextLength : 0;
            feed.ScrollToCaret();
        }
        async Task SendMessage()
        {
            var files = SelectedFiles();
            if (files.Length != 0) { await FileAction(() => SendAttachments(files)); return; }
            if (selected == null || String.IsNullOrWhiteSpace(compose.Text)) return;
            SaveDraft();
            var draft = drafts[selected.channel_id];
            compose.ReadOnly = true;
            try {
                await client.Send(membership, selected.channel_id, draft.Id, draft.Body);
                drafts.Remove(selected.channel_id); compose.Clear(); before = long.MaxValue;
                await LoadPage();
            }
            finally { compose.ReadOnly = false; }
        }
    }

#if !DESKTOP_TEST
    internal static class Program
    {
        [STAThread]
        static void Main()
        {
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            string profiles = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Noise", "Memberships");
            Application.Run(new ChatForm(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "noise-probe.exe"), profiles));
        }
    }
#endif
}
