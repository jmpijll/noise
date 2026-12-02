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
        readonly Panel entry = new Panel { Dock = DockStyle.Fill, AutoScroll = true, Margin = Padding.Empty };
        readonly SplitContainer chat = Divider("Channel pane width");
        readonly Label status = LabelFor("");
        readonly Label identity = LabelFor("");
        readonly Label heading = LabelFor("");
        readonly Label chatHeaderMeta = LabelFor("");
        readonly Panel chatHeaderSep = new Panel { Size = Dpi.Sz(1, 13), Margin = Dpi.Pad(0, 15, 8, 15), Visible = false, Tag = "hairline" };
        readonly TreeView channels = new BufferedTreeView();
        TableLayoutPanel mainGrid;
        Channel mediaRoom;
        Member[] roomMembers = new Member[0];
        bool viewingVoice;
        readonly TableLayoutPanel conversation = Grid(1, 4);
        readonly Label roomCount = LabelFor("");
        readonly CheckedListBox streams = new CheckedListBox { Dock = DockStyle.Fill, IntegralHeight = false, CheckOnClick = true,
            AccessibleName = "Select up to two live video streams", DisplayMember = "Label", BorderStyle = BorderStyle.None };
        readonly Button watch = ButtonFor("Watch");
        readonly ChromeButton stopWatch = new ChromeButton("Stop watching", "close") { Danger = true, AccessibleName = "Stop watching" };
        readonly Label playbackStatus = LabelFor("");
        readonly string playerPath;
        Process player;
        bool settingStreams;
        readonly RichTextBox feed = new RichTextBox();
        readonly TextBox compose = new PlaceholderTextBox(), memberFile = new TextBox(), knownFile = new TextBox();
        readonly TextBox invite = new TextBox(), display = new TextBox(), username = new TextBox(), password = new TextBox();
        readonly ChromeButton older = new ChromeButton("Older") { AccessibleName = "Older messages" };
        readonly ChromeButton latest = new ChromeButton("Latest") { AccessibleName = "Latest messages" };
        readonly ChromeButton returnToVoice = new ChromeButton("Return to voice", "speaker") { LiveIcon = true, Visible = false };
        readonly EntryButton send = new EntryButton { Text = "Send", TrailingIcon = "arrow-right", CompactRadius = true, SoftWhenDisabled = true, Tag = "primary" };
        readonly ChromeButton inviteFriend = new ChromeButton("Invite", "invite") { AccessibleName = "Invite a friend" };
        readonly Timer timer = new Timer { Interval = 1000 };
        readonly Stopwatch checkedPage = new Stopwatch(), sinceRefresh = new Stopwatch();
        readonly Dictionary<long, Draft> drafts = new Dictionary<long, Draft>();
        Dictionary<long, string> members = new Dictionary<long, string>();
        string membership;
        Channel selected;
        Page page;
        long before = long.MaxValue;
        bool busy, binding, backgroundRefreshing;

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
            DoubleBuffered = true;
            AutoScaleMode = AutoScaleMode.None;
            Font = InterfaceFont.Create();
            InitStudioFonts();
            Text = "Noise";
            MinimumSize = Dpi.Sz(820, 480);
            ClientSize = Dpi.Sz(1200, 720);
            StartPosition = FormStartPosition.CenterScreen;
            var root = Grid(1, 3);
            root.Margin = Padding.Empty;
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, Dpi.S(40)));
            root.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            root.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            root.Controls.Add(BuildHeader(), 0, 0);
            var surface = new BufferedPanel { Dock = DockStyle.Fill, Margin = Padding.Empty };
            surface.Controls.Add(entry); surface.Controls.Add(chat);
            surface.Controls.Add(BuildSupersededBanner());
            var workspace = Grid(2, 1); workspace.Margin = Padding.Empty;
            workspace.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, Dpi.S(52)));
            workspace.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            workspace.Controls.Add(BuildServerRail(), 0, 0);
            workspace.Controls.Add(surface, 1, 0);
            root.Controls.Add(workspace, 0, 1);
            root.Controls.Add(status, 0, 2);
            Controls.Add(root);
            BuildEntry();
            BuildChat();
            inviteFriend.Visible = false;
            inviteFriend.Click += (s, e) => InviteFriend();
            chat.Hide();
            LoadAppearance();
            LoadVoicePreferences();
            UpdateServerRail();
            try
            {
                if (File.Exists(recent)) memberFile.Text = knownFile.Text = File.ReadAllText(recent);
            }
            catch (IOException) {}
            catch (UnauthorizedAccessException) {}
            ShowEntry(File.Exists(memberFile.Text) ? EntryMode.Saved : EntryMode.Invite, false);
            timer.Tick += async (s, e) => {
                if (membership == null) return;
                UpdateDesktopTypingBar();
                if (desktopSuperseded) return;
                if (page != null && page.messages.Any(m => m.expires_at_ms.HasValue)) RenderPage();
                if (!busy && !backgroundRefreshing && !settingsOpen && sinceRefresh.ElapsedMilliseconds >= (voiceConnected || screenShare != null ? 5000 : 20000))
                    await BackgroundRefresh();
                else if (sinceRoster.ElapsedMilliseconds >= 15000 && rosterRequest.IsCompleted)
                    await RefreshOnlineMembers(false);
            };
            InitDesktopEnhancements();
            Shown += (s, e) => { LayoutPanes(false); timer.Start(); };
            FormClosed += (s, e) => { timer.Dispose(); previewScope.Cancel(); EndRoomMedia(); StopPlayer(); DisposeDesktopEnhancements(); };
            Disposed += (s, e) => ReleaseWorkspace();
            Disposed += (s, e) => { DisposeWorkspaceImages(); voiceGlyph.Dispose(); };
        }

        static TableLayoutPanel Grid(int cols, int rows)
        {
            return new BufferedTablePanel { ColumnCount = cols, RowCount = rows, Dock = DockStyle.Fill };
        }
        static SplitContainer Divider(string label)
        {
            return new SplitContainer { Dock = DockStyle.Fill, Margin = Padding.Empty,
                AccessibleName = label, Size = Dpi.Sz(760, 500), SplitterWidth = Math.Max(2, Dpi.S(2)), Tag = "stage" };
        }
        void LayoutPanes(bool equal)
        {
            if (chat.Width < Dpi.S(600)) return;
            chat.SplitterDistance = Math.Max(chat.Panel1MinSize, Math.Min(chat.Width - chat.Panel2MinSize - chat.SplitterWidth, Dpi.S(228)));
        }
        static Label LabelFor(string text)
        {
            return new Label { Text = text, AutoSize = true, UseMnemonic = false,
                Anchor = AnchorStyles.Left, Margin = Dpi.Pad(4, 6, 4, 6) };
        }
        static Button ButtonFor(string text)
        {
            return new EntryButton { Text = text, AutoSize = true, AutoSizeMode = AutoSizeMode.GrowAndShrink,
                Padding = Dpi.Pad(6, 2, 6, 2), UseVisualStyleBackColor = true };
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
        void UpdateReturnToVoiceButton()
        {
            bool show = voiceConnected && mediaRoom != null && !viewingVoice;
            returnToVoice.Visible = show;
            if (!show) return;
            returnToVoice.Text = "Return to " + mediaRoom.name;
            returnToVoice.AccessibleName = returnToVoice.Text;
            returnToVoice.FitWidth(fontSmall);
            returnToVoice.Invalidate();
        }
        void BuildChat()
        {
            chat.Panel1MinSize = Dpi.S(200); chat.Panel2MinSize = Dpi.S(470);
            chat.Paint += (s, e) => {
                if (palette == null) return;
                using (var pen = new Pen(palette.Hairline))
                    e.Graphics.DrawLine(pen, chat.SplitterDistance, 0, chat.SplitterDistance, chat.Height);
            };
            conversation.Tag = "stage"; conversation.Padding = Padding.Empty; conversation.Margin = Padding.Empty;
            conversation.RowStyles.Add(new RowStyle(SizeType.Absolute, Dpi.S(44)));
            conversation.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            conversation.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            conversation.RowStyles.Add(new RowStyle(SizeType.AutoSize));

            mainGrid = Grid(2, 1); mainGrid.Margin = Padding.Empty; mainGrid.Tag = "stage";
            mainGrid.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            mainGrid.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, Dpi.S(208)));
            var center = new BufferedPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, Tag = "stage" };
            center.Controls.Add(conversation);
            center.Controls.Add(BuildVoiceRoom());
            mainGrid.Controls.Add(center, 0, 0);
            mainGrid.Controls.Add(BuildOnlineMembers(), 1, 0);
            chat.Panel2.Controls.Add(mainGrid);
            chat.Panel1.Controls.Add(BuildNavigation());

            // 44px Chat Channel Header (aligned with sidebar server header and right roster header)
            var bar = Grid(2, 1); bar.Tag = "subbar"; bar.Margin = Padding.Empty;
            bar.Padding = Dpi.Pad(16, 0, 16, 1);
            bar.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            bar.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            bar.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            bar.Paint += (s, e) => {
                if (palette == null) return;
                using (var pen = new Pen(palette.Hairline)) e.Graphics.DrawLine(pen, 0, bar.Height - 1, bar.Width, bar.Height - 1);
            };
            var barLeft = new BufferedFlowPanel { Dock = DockStyle.Fill, WrapContents = false, Margin = Padding.Empty, Padding = Padding.Empty, Tag = "subbar" };
            var hashIcon = new BufferedPanel { Size = Dpi.Sz(16, 16), Margin = Dpi.Pad(0, 14, 8, 13), Tag = "subbar" };
            hashIcon.Paint += (s, e) => {
                if (palette == null) return;
                e.Graphics.Clear(palette.Canvas);
                StudioIcons.Draw(e.Graphics, "hash", new Rectangle(0, 0, hashIcon.Width, hashIcon.Height), palette.Muted, 1.75f);
            };
            heading.Font = fontTitle; heading.AutoSize = true; heading.Margin = Dpi.Pad(0, 11, 8, 10);
            heading.Tag = "channel";
            chatHeaderMeta.Font = fontSmall; chatHeaderMeta.Tag = "muted"; chatHeaderMeta.Margin = Dpi.Pad(0, 13, 8, 11);
            chatHeaderMeta.Visible = false;
            barLeft.Controls.Add(hashIcon);
            barLeft.Controls.Add(heading);
            barLeft.Controls.Add(chatHeaderSep);
            barLeft.Controls.Add(chatHeaderMeta);
            bar.Controls.Add(barLeft, 0, 0);

            var barRight = new BufferedFlowPanel { AutoSize = true, AutoSizeMode = AutoSizeMode.GrowAndShrink, Anchor = AnchorStyles.Right, WrapContents = false, Margin = Padding.Empty, Padding = Padding.Empty, Tag = "subbar" };
            older.FitWidth(fontSmall); latest.FitWidth(fontSmall);
            older.Visible = false; latest.Visible = false;
            returnToVoice.Margin = Padding.Empty;
            returnToVoice.Click += (s, e) => ShowJoinedRoom();
            barRight.Controls.Add(older);
            barRight.Controls.Add(latest);
            barRight.Controls.Add(returnToVoice);
            bar.Controls.Add(barRight, 1, 0);
            conversation.Controls.Add(bar, 0, 0);

            feed.Dock = DockStyle.Fill; feed.ReadOnly = true; feed.DetectUrls = false; feed.HideSelection = false;
            feed.BackColor = SystemColors.Window; feed.AccessibleName = "Channel history";
            feed.Margin = Dpi.Pad(16, 8, 16, 4);
            feed.BorderStyle = channels.BorderStyle = BorderStyle.None;
            feed.HandleCreated += (s, e) => { if (palette != null) ThemeScroll(feed.Handle, palette); };
            conversation.Controls.Add(feed, 0, 1);

            var composerWrap = new BufferedPanel { Dock = DockStyle.Top, AutoSize = true, Padding = Dpi.Pad(16, 4, 16, 12), Margin = Padding.Empty, Tag = "stage" };
            var editor = new EntryField { ColumnCount = 5, RowCount = 1, AutoSize = false, Height = Dpi.S(40), Dock = DockStyle.Top, Padding = Dpi.Pad(6, 5, 6, 5), Margin = Padding.Empty };
            editor.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            editor.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            editor.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            editor.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            editor.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            editor.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            filesButton.Tag = "quiet"; filesButton.AutoSize = false; filesButton.Height = Dpi.S(28); filesButton.Width = Dpi.S(28);
            filesButton.Anchor = AnchorStyles.Left;
            filesButton.Margin = Dpi.Pad(0, 0, 4, 0); filesButton.Padding = Padding.Empty;
            filesButton.Font = fontSmallBold; filesButton.AccessibleName = "Attach files";
            var emojiBtn = new EntryButton { Text = "☺", Tag = "quiet", AutoSize = false, Size = Dpi.Sz(28, 28), Anchor = AnchorStyles.Left, Margin = Dpi.Pad(0, 0, 4, 0), Padding = Padding.Empty, Font = fontSmallBold, AccessibleName = "Insert emoji" };
            emojiBtn.Click += (s, e) => ToggleDesktopEmojiPicker(emojiBtn);
            var gifBtn = new EntryButton { Text = "GIF", Tag = "quiet", AutoSize = false, Size = Dpi.Sz(34, 28), Anchor = AnchorStyles.Left, Margin = Dpi.Pad(0, 0, 6, 0), Padding = Padding.Empty, Font = fontMicroBold, AccessibleName = "Send GIF" };
            gifBtn.Click += (s, e) => ToggleDesktopGifPicker(gifBtn);
            compose.Multiline = true; compose.Height = Dpi.S(20); compose.Dock = DockStyle.Fill; compose.BorderStyle = BorderStyle.None;
            compose.Margin = Dpi.Pad(2, 6, 6, 2);
            compose.ScrollBars = ScrollBars.None; compose.AccessibleName = "Message";
            compose.MaxLength = 32768;
            compose.Enter += (s, e) => editor.Invalidate();
            compose.Leave += (s, e) => editor.Invalidate();
            send.AutoSize = false; send.Size = Dpi.Sz(76, 28); send.Anchor = AnchorStyles.Right; send.Margin = Padding.Empty;
            send.Font = fontSmallBold; send.Cursor = Cursors.Hand;
            editor.Controls.Add(filesButton, 0, 0);
            editor.Controls.Add(emojiBtn, 1, 0);
            editor.Controls.Add(gifBtn, 2, 0);
            editor.Controls.Add(compose, 3, 0);
            editor.Controls.Add(send, 4, 0);
            filesButton.Click += (s, e) => BuildFileMenu();
            SetupFileInput();
            SetupFeedExtras();
            composerWrap.Controls.Add(editor);
            composerWrap.Controls.Add(BuildChatExtrasStrip());
            conversation.Controls.Add(draftShelf, 0, 2);
            conversation.Controls.Add(composerWrap, 0, 3);

            channels.AfterSelect += async (s, e) => {
                var chosen = e.Node.Tag as Channel;
                if (binding || busy || chosen == null || chosen.kind == "voice") return;
                await Act(() => OpenTextChannel(chosen));
            };
            channels.NodeMouseClick += async (s, e) => {
                if (e.Button == MouseButtons.Right && e.Node != null && e.Node.Tag is Member) {
                    ShowMemberProfile((Member)e.Node.Tag, channels, channels.PointToScreen(e.Location));
                    return;
                }
                if (e.Button != MouseButtons.Left) return;
                if (e.Node != null && e.Node.Tag is Member) {
                    var occupant = (Member)e.Node.Tag;
                    var liveTrack = streams.Items.Cast<Track>().FirstOrDefault(t => t.member_id == occupant.member_id);
                    if (liveTrack != null) {
                        ShowJoinedRoom();
                        if (player != null && watchedSources.Any(liveTrack.Matches)) { SetStreamFocus(true); return; }
                        await Act(async () => {
                            for (int i = 0; i < streams.Items.Count; i++) streams.SetItemChecked(i, false);
                            int idx = Array.FindIndex(streams.Items.Cast<Track>().ToArray(), liveTrack.Matches);
                            if (idx >= 0) { streams.SetItemChecked(idx, true); await StartWatch(); }
                        });
                    } else ShowJoinedRoom();
                    return;
                }
                await ActivateVoiceNode(e.Node);
            };
            channels.KeyDown += async (s, e) => {
                if (e.KeyCode != Keys.Enter || !(channels.SelectedNode != null && channels.SelectedNode.Tag is Channel)) return;
                var c = (Channel)channels.SelectedNode.Tag;
                if (c.kind == "voice") { e.SuppressKeyPress = true; await ActivateVoiceNode(channels.SelectedNode); }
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
            compose.TextChanged += (s, e) => { UpdateControls(); if (compose.TextLength > 0) NotifyDesktopTyping(); };
        }

        async Task ActivateVoiceNode(TreeNode node)
        {
            var c = node == null ? null : node.Tag as Channel;
            if (c != null && c.kind == "voice" && c.accessible && !binding && !busy)
                await Act(() => JoinVoiceChannel(c));
        }

        async Task OpenTextChannel(Channel chosen)
        {
            ShowConversation(); SelectChannel(chosen); SelectViewedNode(chosen);
            try { await LoadPage(); }
            catch (SessionEnded) { throw; }
            catch (IOException ex) { ClearPage(); status.Text = ex.Message; }
        }

        async Task BackgroundRefresh()
        {
            if (busy || backgroundRefreshing || membership == null) return;
            backgroundRefreshing = true;
            try { await RefreshHost(); }
            catch (Exception ex) {
                if (IsDisposed) return;
                if (ex is SessionEnded) CloseMember();
                else if (ex is IOException) {
                    SetOnlineMembers(null);
                    status.Text = ex.Message;
                }
            }
            finally {
                backgroundRefreshing = false;
                sinceRefresh.Restart();
            }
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
                else { ClearPage(); ClearRoom(); if(ex is IOException) SetOnlineMembers(null); }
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
            channels.Invalidate();
            serverRail.Enabled = settingsButton.Enabled = !busy;
            entry.Enabled = channels.Enabled = latest.Enabled = !busy;
            dockChannel.Enabled = !busy && voiceConnected;
            watch.Enabled = !busy && streams.CheckedItems.Count >= 1 && streams.CheckedItems.Count <= 2;
            streams.Enabled = !busy;
            compose.Enabled = selected != null;
            send.Enabled = !busy && selected != null && (!String.IsNullOrWhiteSpace(compose.Text) || SelectedFiles().Length > 0);
            UpdateFileControls();
            bool hasOlder = page != null && page.has_more && page.next_before_seq.HasValue;
            older.Enabled = !busy && hasOlder;
            older.Visible = hasOlder;
            latest.Visible = before != long.MaxValue;
        }
        void UpdateChatHeaderMeta()
        {
            string note = before != long.MaxValue ? "Showing earlier messages"
                : selected != null && selected.@private ? "Private channel" : "";
            chatHeaderMeta.Text = note;
            chatHeaderMeta.Visible = chatHeaderSep.Visible = note.Length > 0;
        }
        void InviteFriend()
        {
            if (membership == null || busy) return;
            var issuingMember = membership;
            using (var dialog = new Form { Text = "Invite a friend", Font = Font, AutoScaleMode = AutoScaleMode.None, ClientSize = Dpi.Sz(460, 290),
                StartPosition = FormStartPosition.CenterParent, FormBorderStyle = FormBorderStyle.None, ShowInTaskbar = false }) {
                var layout = Stack(); layout.Padding = Dpi.Pad(20, 14, 20, 16);
                var head = Grid(2, 1); head.AutoSize = true; head.Dock = DockStyle.Top; head.Margin = Dpi.Pad(0, 0, 0, 10);
                head.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100)); head.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
                head.Controls.Add(WorkspaceLabel("Invite a friend", true), 0, 0);
                var closeBtn = WindowButton("Close", "\uE8BB"); closeBtn.Size = Dpi.Sz(28, 28); closeBtn.Dock = DockStyle.None; closeBtn.Click += (s, e) => dialog.Close();
                head.Controls.Add(closeBtn, 1, 0); Append(layout, head);
                var grid = Grid(2, 5);
                grid.AutoSize = true; grid.Dock = DockStyle.Top; grid.Margin = Padding.Empty;
                grid.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
                grid.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
                var expiry = new DateTimePicker { Format = DateTimePickerFormat.Custom, CustomFormat = "yyyy-MM-dd HH:mm",
                    Value = DateTime.Now.AddDays(1), AccessibleName = "Invite expiry", Dock = DockStyle.Fill, Margin = Dpi.Pad(8, 2, 0, 8) };
                var uses = new NumericUpDown { Minimum = 1, Maximum = 10000, Value = 1, AccessibleName = "Maximum uses", Margin = Dpi.Pad(8, 2, 0, 8) };
                var link = new TextBox { ReadOnly = true, Dock = DockStyle.Fill, AccessibleName = "Native invite link", Margin = Dpi.Pad(0, 6, 0, 4) };
                var note = LabelFor(""); note.Tag = "muted"; note.Margin = Dpi.Pad(0, 4, 0, 0);
                var create = ButtonFor("Create link"); create.Tag = "primary";
                var copy = ButtonFor("Copy link"); copy.Enabled = false;
                var actions = new BufferedFlowPanel { Dock = DockStyle.Fill, AutoSize = true, Margin = Dpi.Pad(8, 4, 0, 4) };
                actions.Controls.Add(create); actions.Controls.Add(copy);
                grid.Controls.Add(LabelFor("Expires"), 0, 0); grid.Controls.Add(expiry, 1, 0);
                grid.Controls.Add(LabelFor("Maximum uses"), 0, 1); grid.Controls.Add(uses, 1, 1);
                grid.Controls.Add(actions, 1, 2);
                grid.Controls.Add(link, 0, 3); grid.SetColumnSpan(link, 2);
                grid.Controls.Add(note, 0, 4); grid.SetColumnSpan(note, 2);
                Append(layout, grid);
                dialog.Controls.Add(layout); dialog.AcceptButton = create; dialog.CancelButton = closeBtn;
                PaintControls(dialog, palette.Canvas);
                create.Click += async (s, e) => {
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
                copy.Click += (s, e) => {
                    try { Clipboard.SetText(link.Text); note.Text = "Copied."; }
                    catch (System.Runtime.InteropServices.ExternalException) {
                        link.Focus(); link.SelectAll(); note.Text = "Press Ctrl+C to copy.";
                    }
                };
                ShowWorkspaceDialog(dialog);
            }
        }
        async Task OpenMember(string path)
        {
            if (!File.Exists(path)) throw new ArgumentException("Select an existing membership file.");
            var me = await client.Call<Member>(path, "account", new { op = "whoami" });
            if (membership != null) CloseMember();
            membership = Path.GetFullPath(path);
            currentMember = me; UpdateServerRail();
            identity.Text = me.display_name;
            ownMemberId = me.member_id;
            UpdateSelfDetails();
            inviteFriend.Visible = me.rank == "owner" || !String.IsNullOrEmpty(me.username);
            memberFile.Text = knownFile.Text = membership;
            AcceptButton = null; entry.Hide(); status.Visible = false; chat.Show(); LayoutPanes(false);
            ApplyRosterVisibility();
            try { Directory.CreateDirectory(profiles); File.WriteAllText(recent, membership); }
            catch (IOException) {}
            catch (UnauthorizedAccessException) {}
            desktopSuperseded = false;
            if (supersededBanner != null) supersededBanner.Visible = false;
            unreadChannelIds.Clear();
            desktopTyping.Clear();
            SetDesktopReply(null);
            await RefreshHost(true);
            if (!desktopSuperseded && membership != null) StartDesktopEventLoop(membership, rosterSession);
        }
        void CloseMember()
        {
            string oldPath = membership;
            StopDesktopEventLoop();
            desktopSuperseded = false;
            if (supersededBanner != null) supersededBanner.Visible = false;
            unreadChannelIds.Clear();
            desktopTyping.Clear();
            SetDesktopReply(null);
            CloseExtrasPopovers();
            ReleaseWorkspace();
            membership = null; currentMember = null; UpdateServerRail(); ClearWorkspace(); selected = null; drafts.Clear(); members.Clear(); ClearFiles();
            client.CloseSession(oldPath);
            binding = true; channels.Nodes.Clear(); binding = false; ClearRoom();
            sinceRoster.Reset(); SetOnlineMembers(null);
            ClearPage(); compose.Clear(); identity.Text = identityRole.Text = heading.Text = "";
            chat.Hide(); inviteFriend.Visible = false; entry.Show(); ShowEntry(EntryMode.Saved, false);
            UpdateBreadcrumbs();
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
                selected = next; heading.Text = next.name;
                var box = compose as PlaceholderTextBox;
                if (box != null) { box.Placeholder = "Message #" + next.name; box.Invalidate(); }
                UpdateChatHeaderMeta(); UpdateBreadcrumbs();
                return;
            }
            SaveDraft(); selected = next; before = long.MaxValue; ClearPage();
            if (next != null) unreadChannelIds.Remove(next.channel_id);
            SetDesktopReply(null);
            UpdateDesktopTypingBar();
            heading.Text = next == null ? "No text channels" : next.name;
            var placeholder = compose as PlaceholderTextBox;
            if (placeholder != null) { placeholder.Placeholder = next == null ? "" : (next.is_dm ? "Message @" : "Message #") + next.name; placeholder.Invalidate(); }
            Draft draft;
            compose.Text = next != null && drafts.TryGetValue(next.channel_id, out draft) ? draft.Body : "";
            UpdateChatHeaderMeta();
            UpdateBreadcrumbs();
        }
        Task RefreshHost() { return RefreshHost(false); }
        async Task RefreshHost(bool takeover)
        {
            int session = rosterSession;
            string path = membership;
            var listing = await client.Call<ChannelReply>(path, "account", new { op = "list_channels" });
            if (session != rosterSession || IsDisposed) return;
            availableChannels = listing.channels; sections = listing.sections ?? new ChannelSection[0];
            dmChannels = listing.dms ?? new DmChannel[0];
            var dmAsChannels = dmChannels.Select(d => new Channel {
                channel_id = d.channel_id, kind = "text", name = d.peer_name ?? "Direct Message",
                accessible = true, @private = true, is_dm = true, peer_id = d.peer_id
            }).ToArray();
            var accessible = listing.channels.Where(c => c.kind == "text" && c.accessible).Concat(dmAsChannels).ToArray();
            var next = accessible.FirstOrDefault(c => selected != null && c.channel_id == selected.channel_id)
                       ?? accessible.FirstOrDefault();
            binding = true;
            try {
                channels.BeginUpdate();
                if (mediaRoom != null) {
                    mediaRoom = listing.channels.FirstOrDefault(c => c.accessible && c.kind == "voice" && c.channel_id == mediaRoom.channel_id);
                    if (mediaRoom == null) ClearRoom();
                }
                RefreshChannelTree(listing, viewingVoice ? mediaRoom : next);
                SelectChannel(next);
            }
            finally { channels.EndUpdate(); binding = false; }
            var names = await client.Call<DirectoryReply>(path, "account", new { op = "list_members" });
            if (session != rosterSession || IsDisposed) return;
            directory = names.members.ToDictionary(m => m.member_id);
            members = names.members.ToDictionary(m => m.member_id, m => m.display_name);
            Member refreshed;
            if (directory.TryGetValue(ownMemberId, out refreshed)) {
                bool selfChanged = currentMember.display_name != refreshed.display_name || currentMember.rank != refreshed.rank ||
                    currentMember.avatar_hash != refreshed.avatar_hash || currentMember.bio != refreshed.bio;
                currentMember.display_name = refreshed.display_name; currentMember.rank = refreshed.rank;
                currentMember.avatar_hash = refreshed.avatar_hash; currentMember.bio = refreshed.bio;
                currentMember.joined_at = refreshed.joined_at; currentMember.account = refreshed.account; currentMember.roles = refreshed.roles;
                identity.Text = refreshed.display_name;
                UpdateSelfDetails();
                if (selfChanged) identityAvatar.Invalidate();
            }
            await RefreshOnlineMembers(takeover);
            if (session != rosterSession || IsDisposed) return;
            bool imagesChanged = await RefreshWorkspaceImages();
            if (session != rosterSession || IsDisposed) return;
            if (imagesChanged) {
                onlineTree.Invalidate(); tiles.Invalidate(true);
                identityAvatar.Invalidate(); channels.Invalidate();
            }
            await SyncQueuedFiles();
            if (session != rosterSession || IsDisposed) return;
            await LoadPage();
            if (mediaRoom != null) await LoadRoom();
        }
        void ClearRoom() {
            EndRoomMedia();
            mediaRoom = null; roomMembers = new Member[0]; focusStream = false;
            if (theaterMode) { theaterMode = false; rosterOpen = true; ApplyRosterVisibility(); }
            StopPlayer(); streams.Items.Clear(); ShowConversation(); SelectViewedNode(selected); UpdateRoomStage();
            roomCount.Text = playbackStatus.Text = ""; watch.Enabled = false;
            if (streamPickerBar != null) streamPickerBar.Visible = false;
        }
        async Task LoadRoom()
        {
            var room = mediaRoom;
            if (room == null) return;
            int session = rosterSession;
            bool reportLeave = false;
            try {
                var live = await client.Call<PresenceReply>(membership, "presence", new { channel = room.channel_id });
                if (session != rosterSession || room != mediaRoom || IsDisposed) return;
                if (live.channel != room.channel_id || live.members == null) throw new IOException("Presence unavailable.");
                roomMembers = (live.voice_members ?? live.members).Select(id => directory.ContainsKey(id) ? directory[id] : new Member { member_id = id, display_name = "Member #" + id }).ToArray();
                activeSoundboard = live.soundboard;
                RefreshSoundboardDockBar();
                SetStreams(live.tracks ?? new Track[0]);
                MediaPresence(live.tracks);
            }
            catch (SessionEnded) { throw; }
            catch (IOException) {
                if (session != rosterSession || room != mediaRoom || IsDisposed) return;
                reportLeave = voiceConnected;
                ClearRoom(); roomCount.Text = "Presence unavailable.";
            }
            if (reportLeave) await RefreshOnlineMembers();
        }
        void SetStreams(Track[] tracks)
        {
            var previous = streams.CheckedItems.Cast<Track>().ToArray();
            var videos = tracks.Where(t => t.kind == "video" && t.rendition_of == null && (t.codec == "av1" || t.codec == "vp8"))
                .OrderBy(t => t.track).ToArray();
            if (player != null && !watchedSources.Any(source => videos.Any(source.Matches))) {
                StopPlayer(); playbackStatus.Text = "The selected streams have ended.";
            }
            foreach (var t in videos) {
                string name = members.ContainsKey(t.member_id) ? members[t.member_id] : "Member #" + t.member_id;
                t.Label = name + " / " + t.codec.ToUpperInvariant() + " / " + t.track;
            }
            if (streams.Items.Count == videos.Length && videos.Select((t, i) => {
                var old = streams.Items[i] as Track;
                return old != null && old.Matches(t) && old.Label == t.Label && old.game_audio_track == t.game_audio_track;
            }).All(same => same)) return;
            streams.Height = Math.Min(4, Math.Max(1, videos.Length)) * streams.ItemHeight + Dpi.S(8);
            streams.BeginUpdate(); settingStreams = true;
            try {
                streams.Items.Clear();
                foreach (var t in videos) streams.Items.Add(t, previous.Any(t.Matches));
            }
            finally { settingStreams = false; streams.EndUpdate(); }
        }
        async Task StartWatch()
        {
            var room = mediaRoom;
            var chosen = streams.CheckedItems.Cast<Track>().ToArray();
            if (room == null || chosen.Length < 1 || chosen.Length > 2) return;
            await LoadRoom();
            if (!chosen.All(t => streams.Items.Cast<Track>().Any(t.Matches))) {
                playbackStatus.Text = "The selected stream has ended."; return;
            }
            StopPlayer();
            var args = new[] { "watch", membership, room.channel_id.ToString(), String.Join(",", chosen.Select(t => t.track)),
                "--generations", String.Join(",", chosen.Select(t => t.generation)),
                "--embed", PlaybackWindowArgument() };
            var start = new ProcessStartInfo(playerPath, String.Join(" ", args.Select(NativeClient.Quote))) {
                UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true
            };
            var opened = Process.Start(start); player = opened; focusStream = true; streamWatchStartedUtc = DateTime.UtcNow;
            if (streamHero != null) streamHero.Show();
            playbackStage.Show();
            watchedSources = chosen;
            RefreshGameChoices();
            opened.EnableRaisingEvents = true;
            opened.Exited += (s, e) => {
                if (!IsDisposed && IsHandleCreated) {
                    try { BeginInvoke(new Action(() => PlayerExited(opened))); } catch (InvalidOperationException) {}
                }
            };
            opened.OutputDataReceived += (s, e) => {
                if (e.Data == null || !e.Data.StartsWith("video-size ", StringComparison.Ordinal)) return;
                var parts = e.Data.Split(' ');
                byte track; int width, height;
                if (parts.Length != 4 || !Byte.TryParse(parts[1], out track) || !Int32.TryParse(parts[2], out width) ||
                    !Int32.TryParse(parts[3], out height) || width <= 0 || height <= 0) return;
                try { BeginInvoke(new Action(() => {
                    if (player != opened) return;
                    var source = watchedSources.FirstOrDefault(t => t.track == track);
                    if (source == null) return;
                    source.format = new VideoFormat { width = width, height = height, fps = source.format == null ? 0 : source.format.fps };
                    LayoutStreamOverlay();
                    streamHeroTop.Invalidate();
                })); } catch (InvalidOperationException) {}
            };
            opened.BeginOutputReadLine(); opened.BeginErrorReadLine();
            playbackStatus.Text = ""; stopWatch.Visible = true;
            UpdateBreadcrumbs();
            if (opened.HasExited) PlayerExited(opened);
        }
        void PlayerExited(Process exited)
        {
            if (player != exited) return;
            player = null; focusStream = false;
            if (theaterMode) { theaterMode = false; rosterOpen = true; ApplyRosterVisibility(); }
            ClearGameChoice();
            playbackStatus.Text = exited.ExitCode == 0 ? "" : "Viewer unavailable. Check the stream and NVIDIA video support.";
            stopWatch.Visible = false; exited.Dispose();
            UpdateBreadcrumbs();
        }
        void StopPlayer()
        {
            var active = player; player = null; focusStream = false;
            if (streamHero != null) streamHero.Hide();
            playbackStage.Hide(); stopWatch.Visible = false;
            if (theaterMode) { theaterMode = false; rosterOpen = true; ApplyRosterVisibility(); }
            ClearGameChoice();
            UpdateBreadcrumbs();
            if (active == null) return;
            try {
                if (!active.HasExited) { active.Kill(); active.WaitForExit(1500); }
            }
            catch (InvalidOperationException) {}
            finally { active.Dispose(); }
        }
        void ClearPage() { ResetChatPreviews(); page = null; checkedPage.Reset(); lastHistoryRtf = ""; feed.Clear(); }
        async Task LoadPage()
        {
            if (selected != null) {
                int session = rosterSession;
                long channel = selected.channel_id;
                var fresh = await client.History(membership, channel, before);
                if (session != rosterSession || selected == null || selected.channel_id != channel || IsDisposed) return;
                page = fresh;
                checkedPage.Restart(); SyncChatPreviews(); RenderPage();
            }
            UpdateChatHeaderMeta();
            status.Text = before == long.MaxValue ? "" : "Showing earlier messages";
        }
        void RenderPage()
        {
            RenderWorkspaceHistory();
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
                await client.Send(membership, selected.channel_id, draft.Id, draft.Body, replyingToSeq);
                SetDesktopReply(null);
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
            Dpi.EnableAwareness();
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            string noiseDir = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Noise");
            DesktopLog.Init(noiseDir);
            DesktopLog.Write("app", "Startup dpiScale=" + Dpi.Factor.ToString("0.##", System.Globalization.CultureInfo.InvariantCulture));
            string profiles = Path.Combine(noiseDir, "Memberships");
            Application.Run(new ChatForm(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "noise-probe.exe"), profiles));
        }
    }
#endif
}
