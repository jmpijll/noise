using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Text;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm
    {
        readonly Button settingsButton = ButtonFor("\uE713");
        readonly EntryButton serverPaneMenu = new EntryButton { Text = "Server", ServerChevron = true, UseMnemonic = false };
        readonly Label serverOnlineCount = LabelFor("");
        readonly Label identityRole = LabelFor("");
        readonly PictureBox identityAvatar = new PictureBox { Size = Dpi.Sz(30, 30), Anchor = AnchorStyles.Left, Margin = Padding.Empty, AccessibleName = "Your avatar" };
        TreeNode hoveredChannelNode;
        ChannelSection[] sections = new ChannelSection[0];
        Channel[] availableChannels = new Channel[0];
        Dictionary<long, Member> directory = new Dictionary<long, Member>();
        readonly Dictionary<string, Bitmap> images = new Dictionary<string, Bitmap>();
        Bitmap portraits;
        readonly Dictionary<string, string> rtfAvatars = new Dictionary<string, string>();
        Member currentMember;
        bool settingsOpen;
        string navSignature, lastHistoryRtf;
        bool IsOwner { get { return currentMember != null && currentMember.rank == "owner"; } }

        Label WorkspaceLabel(string text, bool headingStyle)
        {
            var label = LabelFor(text);
            var face = new Font(Font.FontFamily, headingStyle ? 11.5f : 8.5f, FontStyle.Bold);
            label.Font = face;
            label.Disposed += (s, e) => face.Dispose();
            label.Margin = Dpi.Pad(0, headingStyle ? 5 : 12, 0, 6);
            if (!headingStyle) label.Tag = "muted";
            return label;
        }
        static string FormatRoleLabel(Member m)
        {
            if (m == null) return "";
            if (m.rank == "owner") return "Owner";
            if (m.rank == "moderator") return "Moderator";
            if (!String.IsNullOrEmpty(m.role_name) && !String.Equals(m.role_name, "Members", StringComparison.OrdinalIgnoreCase))
                return m.role_name;
            return "";
        }
        void UpdateSelfDetails()
        {
            if (currentMember == null) { identityRole.Text = ""; return; }
            string role = FormatRoleLabel(currentMember);
            if (String.IsNullOrEmpty(role)) role = "Member";
            string where = voiceConnected && mediaRoom != null ? "In " + mediaRoom.name : "Online";
            identityRole.Text = role + " · " + where;
        }
        Control BuildNavigation()
        {
            var side = Grid(1, 4);
            side.Tag = "sidebar"; side.Padding = Padding.Empty; side.Margin = Padding.Empty;
            side.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            side.RowStyles.Add(new RowStyle(SizeType.Absolute, Dpi.S(44)));
            side.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            side.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            side.RowStyles.Add(new RowStyle(SizeType.AutoSize));

            var serverHeader = Grid(2, 1);
            serverHeader.Tag = "sidebar"; serverHeader.Margin = Padding.Empty; serverHeader.Padding = Dpi.Pad(8, 0, 12, 1);
            serverHeader.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            serverHeader.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            serverHeader.Paint += (s, e) => {
                if (palette == null) return;
                using (var pen = new Pen(palette.Hairline))
                    e.Graphics.DrawLine(pen, 0, serverHeader.Height - 1, serverHeader.Width, serverHeader.Height - 1);
            };
            serverPaneMenu.TextAlign = ContentAlignment.MiddleLeft; serverPaneMenu.Tag = "switch";
            serverPaneMenu.Dock = DockStyle.Fill; serverPaneMenu.AutoSize = false; serverPaneMenu.Height = Dpi.S(30);
            serverPaneMenu.Margin = Dpi.Pad(0, 6, 4, 6); serverPaneMenu.Padding = Padding.Empty;
            serverPaneMenu.Font = fontSubTitle; serverPaneMenu.Cursor = Cursors.Hand;
            serverPaneMenu.Click += (s, e) => ShowCurrentServerMenu(serverPaneMenu);
            serverOnlineCount.Font = fontMicro; serverOnlineCount.Tag = "muted";
            serverOnlineCount.Anchor = AnchorStyles.Right; serverOnlineCount.Margin = Dpi.Pad(4, 0, 0, 0);
            serverHeader.Controls.Add(serverPaneMenu, 0, 0);
            serverHeader.Controls.Add(serverOnlineCount, 1, 0);
            side.Controls.Add(serverHeader, 0, 0);

            var channelWrap = new BufferedPanel { Dock = DockStyle.Fill, Tag = "sidebar", Padding = Dpi.Pad(8, 8, 8, 4), Margin = Padding.Empty };
            channels.Dock = DockStyle.Fill; channels.Tag = "sidebar";
            channels.ShowLines = false; channels.ShowRootLines = false;
            channels.HideSelection = false; channels.FullRowSelect = true; channels.Indent = Dpi.S(12); channels.ItemHeight = Dpi.S(30);
            channels.AccessibleName = "Channels grouped by section"; channels.DrawMode = TreeViewDrawMode.OwnerDrawAll;
            channels.DrawNode += DrawChannel;
            channels.MouseMove += (s, e) => {
                var hit = channels.GetNodeAt(e.Location);
                if (hit != hoveredChannelNode) { hoveredChannelNode = hit; channels.Invalidate(); }
            };
            channels.MouseLeave += (s, e) => {
                if (hoveredChannelNode != null) { hoveredChannelNode = null; channels.Invalidate(); }
            };
            channels.HandleCreated += (s, e) => {
                Dpi.EnableTreeDoubleBuffer(channels);
                if (palette != null) ThemeScroll(channels.Handle, palette);
            };
            channelWrap.Controls.Add(channels);
            side.Controls.Add(channelWrap, 0, 1);

            side.Controls.Add(BuildVoiceDock(), 0, 2);

            var me = Grid(3, 1); me.Tag = "self-strip"; me.AutoSize = true;
            me.Margin = Padding.Empty; me.Padding = Dpi.Pad(10, 8, 8, 8);
            me.Paint += (s, e) => {
                if (palette == null) return;
                using (var pen = new Pen(palette.Hairline)) e.Graphics.DrawLine(pen, 0, 0, me.Width, 0);
            };
            me.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, Dpi.S(36)));
            me.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            me.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, Dpi.S(30)));
            identityAvatar.Paint += (s, e) => {
                if (palette == null) return;
                e.Graphics.Clear(palette.SelfStrip);
                e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
                int avD = Dpi.S(28);
                DrawAvatar(e.Graphics, new Rectangle(0, Dpi.S(1), avD, avD), currentMember);
                if (currentMember != null) {
                    using (var ring = new SolidBrush(palette.SelfStrip)) e.Graphics.FillEllipse(ring, Dpi.S(19), Dpi.S(20), Dpi.S(11), Dpi.S(11));
                    using (var dot = new SolidBrush(palette.Voice)) e.Graphics.FillEllipse(dot, Dpi.S(21), Dpi.S(22), Dpi.S(7), Dpi.S(7));
                }
            };
            var selfMeta = Grid(1, 2); selfMeta.Tag = "self-strip"; selfMeta.AutoSize = true;
            selfMeta.Dock = DockStyle.Fill; selfMeta.Margin = Padding.Empty; selfMeta.Padding = Dpi.Pad(0, 0, 4, 0);
            selfMeta.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            selfMeta.RowStyles.Add(new RowStyle(SizeType.Absolute, Dpi.S(17)));
            selfMeta.RowStyles.Add(new RowStyle(SizeType.Absolute, Dpi.S(16)));
            identity.AutoEllipsis = true; identity.AutoSize = false; identity.Dock = DockStyle.Fill;
            identity.Margin = Padding.Empty; identity.TextAlign = ContentAlignment.BottomLeft; identity.Font = fontCompactBold;
            identityRole.AutoEllipsis = true; identityRole.AutoSize = false; identityRole.Dock = DockStyle.Fill;
            identityRole.Margin = Padding.Empty; identityRole.TextAlign = ContentAlignment.TopLeft;
            identityRole.Font = fontMicro; identityRole.Tag = "muted";
            selfMeta.Controls.Add(identity, 0, 0);
            selfMeta.Controls.Add(identityRole, 0, 1);
            identityAvatar.Cursor = identity.Cursor = identityRole.Cursor = Cursors.Hand;
            EventHandler openSelfProfile = (s, e) => { if (currentMember != null) ShowMemberProfile(currentMember, identityAvatar); };
            identityAvatar.Click += openSelfProfile;
            identity.Click += openSelfProfile;
            identityRole.Click += openSelfProfile;
            me.Controls.Add(identityAvatar, 0, 0);
            me.Controls.Add(selfMeta, 1, 0);
            ConfigureGear(settingsButton);
            settingsButton.Click += (s, e) => OpenSettings("Profile");
            me.Controls.Add(settingsButton, 2, 0);
            side.Controls.Add(me, 0, 3);
            return side;
        }
        bool MemberIsStreaming(long memberId)
        {
            return liveMedia.Any(t => t.kind == "video" && t.rendition_of == null && t.member_id == memberId)
                || (screenShare != null && memberId == ownMemberId);
        }
        void DrawChannel(object sender, DrawTreeNodeEventArgs e)
        {
            if (palette == null || e.Bounds.Height < 1) return;
            var channel = e.Node.Tag as Channel;
            var participant = e.Node.Tag as Member;
            bool focused = channels.SelectedNode == e.Node && channels.Focused;
            bool hovered = hoveredChannelNode == e.Node;
            var active = viewingVoice ? mediaRoom : selected;
            bool chosen = channel != null && active != null && active.channel_id == channel.channel_id;
            var voiceRoom = mediaRoom;
            bool inVoice = voiceConnected && channel != null && voiceRoom != null && channel.channel_id == voiceRoom.channel_id;
            int y = e.Bounds.Top;
            var row = new Rectangle(0, y, channels.ClientSize.Width, e.Bounds.Height);
            e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
            using (var brush = new SolidBrush(channels.BackColor)) e.Graphics.FillRectangle(brush, row);

            if (participant != null) {
                int guideX = Dpi.S(16);
                using (var guide = new Pen(palette.Hairline)) e.Graphics.DrawLine(guide, guideX, row.Top, guideX, row.Bottom);
                var pill = new Rectangle(guideX + Dpi.S(7), row.Top + Dpi.S(2), Math.Max(1, row.Width - guideX - Dpi.S(9)), row.Height - Dpi.S(4));
                if (hovered && pill.Width > Dpi.S(12))
                    using (var path = Rounded(pill, Dpi.S(10)))
                    using (var fill = new SolidBrush(Palette.Mix(channels.BackColor, palette.Text, .04))) e.Graphics.FillPath(fill, path);
                int avD = Dpi.S(18);
                int avX = guideX + Dpi.S(12), avY = y + (row.Height - avD) / 2;
                bool streaming = MemberIsStreaming(participant.member_id);
                bool isSelf = participant.member_id == ownMemberId;
                bool selfMuted = isSelf && (muted || deafened);
                bool localMuted = !isSelf && GetUserVolume(participant.member_id) == 0;
                DrawAvatar(e.Graphics, new Rectangle(avX, avY, avD, avD), participant);
                if (streaming) {
                    using (var ring = new Pen(palette.Voice, Dpi.Sf(1.5f))) e.Graphics.DrawEllipse(ring, avX - 1, avY - 1, avD + 2, avD + 2);
                }
                int rightSpace = streaming ? Dpi.S(42) : (selfMuted || localMuted) ? Dpi.S(22) : Dpi.S(6);
                TextRenderer.DrawText(e.Graphics, participant.display_name, fontSmall,
                    new Rectangle(avX + Dpi.S(25), y, Math.Max(1, row.Width - (avX + Dpi.S(25)) - rightSpace), row.Height),
                    streaming ? palette.Text : palette.TextSecondary,
                    TextFormatFlags.EndEllipsis | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix | TextFormatFlags.SingleLine);
                if (streaming) {
                    var badge = new Rectangle(row.Right - Dpi.S(38), y + (row.Height - Dpi.S(15)) / 2, Dpi.S(32), Dpi.S(15));
                    using (var bp = Rounded(badge, Dpi.S(6)))
                    using (var bf = new SolidBrush(Palette.Mix(channels.BackColor, palette.Stream, .18))) e.Graphics.FillPath(bf, bp);
                    TextRenderer.DrawText(e.Graphics, "LIVE", fontTag, badge, palette.Stream,
                        TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPadding);
                } else if (localMuted || selfMuted) {
                    int ic = Dpi.S(12);
                    StudioIcons.Draw(e.Graphics, localMuted ? "speaker-off" : "mic-off", new Rectangle(row.Right - ic - Dpi.S(7), y + (row.Height - ic) / 2, ic, ic), palette.Danger, Dpi.Sf(1.8f));
                }
                if (focused) ControlPaint.DrawFocusRectangle(e.Graphics, Rectangle.Inflate(row, -1, -1), palette.Muted, channels.BackColor);
                return;
            }

            if (channel == null) {
                // Section header (uppercase group label like TEXT / VOICE)
                var textRect = new Rectangle(Dpi.S(8), y + Dpi.S(6), Math.Max(1, row.Width - Dpi.S(12)), Math.Max(1, row.Height - Dpi.S(8)));
                string title = e.Node.Text.ToUpperInvariant();
                if (!e.Node.IsExpanded) title = "› " + title;
                TextRenderer.DrawText(e.Graphics, title, fontSection, textRect, palette.Muted,
                    TextFormatFlags.EndEllipsis | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding);
                if (focused) ControlPaint.DrawFocusRectangle(e.Graphics, Rectangle.Inflate(row, -1, -1), palette.Muted, channels.BackColor);
                return;
            }

            var itemRect = new Rectangle(0, y + 1, Math.Max(1, row.Width - 1), row.Height - 2);
            if (chosen && itemRect.Width > Dpi.S(14)) {
                using (var path = Rounded(itemRect, Dpi.S(10)))
                using (var brush = new SolidBrush(palette.Elevated)) e.Graphics.FillPath(brush, path);
                using (var bar = new SolidBrush(palette.Accent))
                using (var pill = Rounded(new Rectangle(0, itemRect.Top + Dpi.S(5), Dpi.S(3), Math.Max(Dpi.S(6), itemRect.Height - Dpi.S(10))), Dpi.S(3)))
                    e.Graphics.FillPath(bar, pill);
            } else if (hovered && itemRect.Width > Dpi.S(14)) {
                using (var path = Rounded(itemRect, Dpi.S(10)))
                using (var brush = new SolidBrush(Palette.Mix(channels.BackColor, palette.Text, .045))) e.Graphics.FillPath(brush, path);
            }

            int x = Dpi.S(9), chIcon = Dpi.S(15);
            Color iconColor = inVoice ? palette.Voice : chosen ? palette.Text : palette.Muted;
            DrawChannelIcon(e.Graphics, new Rectangle(x, y + (row.Height - chIcon) / 2, chIcon, chIcon), channel, iconColor);
            x += Dpi.S(23);
            int voiceOccupants = inVoice ? VoiceParticipants().Count : 0;
            int right = voiceOccupants > 0 ? Dpi.S(24) : Dpi.S(8);
            TextRenderer.DrawText(e.Graphics, e.Node.Text, chosen ? fontBodyBold : Font,
                new Rectangle(x, y, Math.Max(1, row.Width - x - right), row.Height),
                chosen || inVoice ? palette.Text : palette.TextSecondary,
                TextFormatFlags.EndEllipsis | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding);
            if (voiceOccupants > 0) {
                TextRenderer.DrawText(e.Graphics, voiceOccupants.ToString(), fontMicro,
                    new Rectangle(row.Right - Dpi.S(22), y, Dpi.S(16), row.Height), palette.Muted,
                    TextFormatFlags.Right | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPadding);
            }
            if (focused) ControlPaint.DrawFocusRectangle(e.Graphics, Rectangle.Inflate(row, -1, -1), palette.Muted, channels.BackColor);
        }
        TreeNode rosterNode;
        void UpdateVoiceRoster()
        {
            var room=mediaRoom;
            if(rosterNode!=null && (rosterNode.TreeView!=channels || !voiceConnected || room==null || ((Channel)rosterNode.Tag).channel_id!=room.channel_id)){
                rosterNode.Nodes.Clear();rosterNode=null;
            }
            if(!voiceConnected || room==null)return;
            if(rosterNode==null)rosterNode=channels.Nodes.Find("channel-"+room.channel_id,true).FirstOrDefault();
            if(rosterNode==null)return;
            var participants=VoiceParticipants();
            if(rosterNode.Nodes.Count==participants.Count && participants.Select((m,i)=>{
                var previous=(Member)rosterNode.Nodes[i].Tag;
                return previous.member_id==m.member_id && rosterNode.Nodes[i].Text==m.display_name && previous.avatar_hash==m.avatar_hash;
            }).All(matches=>matches))return;
            channels.BeginUpdate();
            try{
                rosterNode.Nodes.Clear();
                foreach(var m in participants)rosterNode.Nodes.Add(m.display_name).Tag=m;
                rosterNode.Expand();
            }finally{channels.EndUpdate();}
        }
        void RefreshChannelTree(ChannelReply listing, Channel current)
        {
            // Keep selection, expansion and scroll positions during periodic presence refresh.
            string signature=new System.Web.Script.Serialization.JavaScriptSerializer().Serialize(new {
                sections=sections.Select(s=>new {s.section_id,s.name}),
                channels=listing.channels.Where(c=>c.accessible).Select(c=>new {c.channel_id,c.name,c.kind,c.section_id,c.icon_hash}),
                dms=(listing.dms ?? new DmChannel[0]).Select(d=>new {d.channel_id,d.peer_id,d.peer_name})
            });
            if(signature==navSignature)return;
            var collapsed=new HashSet<string>(channels.Nodes.Cast<TreeNode>().Where(n=>n.Tag==null && !n.IsExpanded).Select(n=>n.Name));
            long active=current==null ? 0 : current.channel_id;
            channels.Nodes.Clear();
            Action<TreeNodeCollection,IEnumerable<Channel>> add=(nodes,items)=>{
                foreach(var c in items) {
                    var n=nodes.Add("channel-"+c.channel_id,c.name); n.Tag=c;
                    if(c.channel_id==active) channels.SelectedNode=n;
                }
            };
            var visible=listing.channels.Where(c=>c.accessible).ToArray();
            add(channels.Nodes,visible.Where(c=>c.section_id==null));
            foreach(var section in sections) {
                var inSection=visible.Where(c=>c.section_id==section.section_id).ToArray();
                if(inSection.Length==0 && !IsOwner) continue;
                var group=channels.Nodes.Add("s"+section.section_id,section.name);
                add(group.Nodes,inSection);
                if(!collapsed.Contains(group.Name)) group.Expand();
            }
            if(listing.dms!=null && listing.dms.Length>0) {
                var dmGroup=channels.Nodes.Add("dms","Direct Messages");
                var dmItems=listing.dms.Select(d=>new Channel {
                    channel_id=d.channel_id, kind="text", name=d.peer_name ?? "Direct Message",
                    accessible=true, @private=true, is_dm=true, peer_id=d.peer_id
                });
                add(dmGroup.Nodes,dmItems);
                if(!collapsed.Contains(dmGroup.Name)) dmGroup.Expand();
            }
            navSignature=signature;
        }
        static string ImageKey(bool member,long id,string hash) {
            return (member ? "m" : "c")+id+"/"+hash;
        }
        Bitmap SavedImage(bool member,long id,string hash) {
            Bitmap found; return hash!=null && images.TryGetValue(ImageKey(member,id,hash),out found) ? found : null;
        }
        async Task<bool> RefreshWorkspaceImages()
        {
            var wanted=new Dictionary<string,object>();
            foreach(var m in directory.Values.OrderByDescending(m=>m.member_id==ownMemberId))
                if(!String.IsNullOrEmpty(m.avatar_hash))
                    wanted[ImageKey(true,m.member_id,m.avatar_hash)]=new {op="get_member_avatar",member_id=m.member_id};
            foreach(var c in availableChannels.Where(c=>c.accessible && !String.IsNullOrEmpty(c.icon_hash)))
                wanted[ImageKey(false,c.channel_id,c.icon_hash)]=new {op="get_channel_icon",channel_id=c.channel_id};
            bool changed=false;
            foreach(var key in images.Keys.Where(key=>!wanted.ContainsKey(key)).ToArray()) {
                images[key].Dispose(); images.Remove(key); changed=true;
            }
            var path=membership;
            foreach(var pair in wanted.Where(p=>!images.ContainsKey(p.Key)).Take(12)) {
                if(path!=membership || IsDisposed) return changed;
                ImageReply reply;
                try {reply=await client.Call<ImageReply>(path,"account",pair.Value);}
                catch(SessionEnded){throw;}
                catch(IOException){continue;} // Fall back to the default icon if access or connectivity changed during refresh.
                if(path!=membership || IsDisposed) return changed;
                if(reply!=null && reply.hash!=null && pair.Key.EndsWith("/"+reply.hash,StringComparison.Ordinal) && reply.rgba!=null) {
                    images[pair.Key]=FromRgba(reply.rgba); changed=true;
                }
            }
            if(changed) rtfAvatars.Clear();
            return changed;
        }
        static Bitmap FromRgba(string rgba) {
            byte[] data=Convert.FromBase64String(rgba);
            if(data.Length!=4096) throw new IOException("The host returned an invalid image.");
            var image=new Bitmap(32,32,PixelFormat.Format32bppArgb); int i=0;
            for(int y=0;y<32;y++) for(int x=0;x<32;x++,i+=4)
                image.SetPixel(x,y,Color.FromArgb(data[i+3],data[i],data[i+1],data[i+2]));
            return image;
        }
        static string ToRgba(Bitmap image) {
            var raw=new byte[4096]; int i=0;
            for(int y=0;y<32;y++) for(int x=0;x<32;x++) {
                var c=image.GetPixel(x,y); raw[i++]=c.R; raw[i++]=c.G; raw[i++]=c.B; raw[i++]=c.A;
            }
            return Convert.ToBase64String(raw);
        }
        void DisposeWorkspaceImages() {
            if(portraits!=null){portraits.Dispose();portraits=null;}
            foreach(var image in images.Values) image.Dispose();
            images.Clear(); rtfAvatars.Clear();
        }
        void ClearWorkspace() {
            CloseMemberProfile();
            DisposeWorkspaceImages(); sections=new ChannelSection[0]; availableChannels=new Channel[0]; directory.Clear();
            navSignature=null; lastStageSignature=null; lastRosterVisualSignature=null; identityAvatar.Invalidate();
        }
        void RefreshWorkspaceColors() {
            rtfAvatars.Clear(); lastHistoryRtf=null; channels.Invalidate(); onlineTree.Invalidate(); tiles.Invalidate(true); identityAvatar.Invalidate();
            if(compose is PlaceholderTextBox) { ((PlaceholderTextBox)compose).Colors=palette; compose.Invalidate(); }
            if(voiceFooterBar!=null) voiceFooterBar.Invalidate();
            if(streamHeroTop!=null) streamHeroTop.Invalidate();
            if(streamHeroBar!=null) streamHeroBar.Invalidate();
            if(viewSegmented!=null) viewSegmented.Invalidate(true);
            if(page!=null) RenderPage();
        }
        void DrawChannelIcon(Graphics g,Rectangle bounds,Channel c) {
            DrawChannelIcon(g,bounds,c,palette.Muted);
        }
        void DrawChannelIcon(Graphics g,Rectangle bounds,Channel c,Color color) {
            var img=SavedImage(false,c.channel_id,c.icon_hash);
            if(img!=null) {g.DrawImage(img,bounds);return;}
            StudioIcons.Draw(g,c.kind=="voice" ? "speaker" : "hash",bounds,color,1.75f);
        }
        readonly Font voiceGlyph=new Font("Segoe MDL2 Assets",10);
        void DrawAvatar(Graphics g,Rectangle bounds,Member member) {
            if(member==null || palette==null || bounds.Width<1) return;
            var img=SavedImage(true,member.member_id,member.avatar_hash);
            if(img==null && portraits==null)
                using(var stream=typeof(ChatForm).Assembly.GetManifestResourceStream("default-portraits"))
                using(var source=new Bitmap(stream)) portraits=new Bitmap(source);
            int slot=(int)((Math.Max(1L,member.member_id)-1)%4);
            var sourceRect=img==null ? new Rectangle(slot*portraits.Height,0,portraits.Height,portraits.Height)
                                     : new Rectangle(0,0,img.Width,img.Height);
            var state=g.Save();
            try {
                using(var face=new GraphicsPath()){face.AddEllipse(bounds);g.SetClip(face,CombineMode.Intersect);}
                g.InterpolationMode=InterpolationMode.HighQualityBicubic;
                g.DrawImage(img??portraits,bounds,sourceRect,GraphicsUnit.Pixel);
            } finally { g.Restore(state); }
            if(speakingMembers.Contains(member.member_id) && bounds.Width>=14) {
                using(var ring=new Pen(Color.FromArgb(59,165,93),Dpi.Sf(2f)))
                    g.DrawEllipse(ring, bounds.X+1, bounds.Y+1, Math.Max(1,bounds.Width-2), Math.Max(1,bounds.Height-2));
            }
        }
        static string RtfText(string text) {
            var result=new StringBuilder();
            foreach(char c in text??"") {
                if(c=='\r') continue;
                if(c=='\n') result.Append(@"\line ");
                else if(c=='\t') result.Append(@"\tab ");
                else if(c=='\\'||c=='{'||c=='}') result.Append('\\').Append(c);
                else if(c>=32 && c<127) result.Append(c);
                else result.Append(@"\u").Append((short)c).Append('?');
            }
            return result.ToString();
        }
        static string RtfColor(Color c) {return @"\red"+c.R+@"\green"+c.G+@"\blue"+c.B+";";}
        string RtfAvatar(Member member) {
            if(member==null) return "";
            string key=member.member_id+"/"+member.display_name+"/"+member.avatar_hash, pic;
            if(rtfAvatars.TryGetValue(key,out pic)) return pic;
            int px=Dpi.S(32);
            using(var bmp=new Bitmap(px,px,PixelFormat.Format24bppRgb))
            using(var g=Graphics.FromImage(bmp))
            using(var stream=new MemoryStream()) {
                g.Clear(palette.Canvas); DrawAvatar(g,new Rectangle(0,0,px,px),member);
                bmp.Save(stream,ImageFormat.Bmp);
                // RTF expects a DIB without the 14-byte BMP file header.
                var data=stream.ToArray();
                pic=@"{\pict\dibitmap0\picw"+px+@"\pich"+px+@"\picwgoal420\pichgoal420 "+
                    BitConverter.ToString(data,14).Replace("-","")+"} ";
                rtfAvatars[key]=pic; return pic;
            }
        }
        static string FormatBytes(long bytes) {
            if(bytes<1024) return bytes+" B";
            if(bytes<1024*1024) return (bytes/1024.0).ToString("0.#")+" KiB";
            return (bytes/1048576.0).ToString("0.#")+" MiB";
        }
        [System.Runtime.InteropServices.DllImport("user32.dll", EntryPoint="SendMessageW")]
        static extern IntPtr HistoryScroll(IntPtr handle, int message, IntPtr unused, ref Point point);
        void RenderWorkspaceHistory(bool preserveScroll = false) {
            var bodyInk=Palette.Mix(palette.Text,palette.TextSecondary,.22);
            var rtf=new StringBuilder(@"{\rtf1\ansi\uc1{\fonttbl{\f0 ").Append(RtfText(Font.Name)).Append(@";}}{\colortbl;");
            rtf.Append(RtfColor(palette.Text)).Append(RtfColor(palette.Muted)).Append(RtfColor(palette.TextDim)).Append(RtfColor(bodyInk)).Append(RtfColor(palette.Tile)).Append(@"}\f0 ");
            var fileLabels = new List<Attachment>();
            var fileHasPreview = new List<bool>();
            int count=0;
            DateTime? lastDay=null;
            var msgBySeq = page.messages.ToDictionary(m => m.seq);
            foreach(var m in page.messages) {
                if(m.expires_at_ms<=page.server_time_ms+checkedPage.ElapsedMilliseconds)continue;
                var created=DateTimeOffset.FromUnixTimeMilliseconds(m.created_at_ms).LocalDateTime;
                if(!lastDay.HasValue || lastDay.Value!=created.Date) {
                    if(count>0)rtf.Append(@"\par ");
                    string dayLabel=created.Date==DateTime.Today ? "Today" : created.ToString("MMM d, yyyy");
                    if(!String.IsNullOrEmpty(currentServerLabel.Text)) dayLabel+=" · "+currentServerLabel.Text;
                    rtf.Append(@"\pard\qc\sb40\sa140\cf2\fs17 ").Append(RtfText(dayLabel)).Append(@"\par ");
                    lastDay=created.Date;
                } else if(count>0) {
                    rtf.Append(@"\par ");
                }
                count++;
                if(m.reply_to_seq.HasValue) {
                    Message quoted;
                    string qWho="Message", qTxt="#"+m.reply_to_seq.Value;
                    if(msgBySeq.TryGetValue(m.reply_to_seq.Value, out quoted)) {
                        Member qa=null; if(quoted.author_id.HasValue) directory.TryGetValue(quoted.author_id.Value, out qa);
                        qWho=qa==null ? "Former member" : qa.display_name;
                        qTxt=String.IsNullOrEmpty(quoted.body) ? "[attachment]" : (quoted.body.Length>70 ? quoted.body.Substring(0,70)+"…" : quoted.body);
                    }
                    rtf.Append(@"\pard\ql\li600\sa20\cf2\fs16 ").Append(RtfText("↩ " + qWho + ": " + qTxt)).Append(@"\par ");
                }
                Member author=null;if(m.author_id.HasValue)directory.TryGetValue(m.author_id.Value,out author);
                string role=FormatRoleLabel(author);
                rtf.Append(@"\pard\ql\tx600\sa20\cf1\fs20 ").Append(RtfAvatar(author)).Append(@"\tab\b ")
                    .Append(RtfText(author==null ? "Former member" : author.display_name)).Append(@"\b0 ");
                if(!String.IsNullOrEmpty(role)) rtf.Append(@" \cf2\fs17 ").Append(RtfText(role));
                rtf.Append(@"  \cf3\fs17 ").Append(RtfText(created.ToString("HH:mm")));
                if(m.edited_at_ms.HasValue) rtf.Append(@" \cf2\fs16 (edited)");
                rtf.Append(@"\par\pard\ql\li600\sa140\cf4\fs20 ").Append(RtfText(m.body));
                foreach(var file in m.attachments) {
                    ChatPreview preview;
                    bool hasPrev = chatPreviews.TryGetValue(file.attachment_id, out preview) && !String.IsNullOrEmpty(preview.Rtf);
                    if(hasPrev)
                        rtf.Append(@"\line ").Append(preview.Rtf);
                    rtf.Append(@"\line {\highlight5\cf2\fs17  {\ul ")
                        .Append(FileLabelToken(fileLabels.Count)).Append(@"}   \cf3 ")
                        .Append(RtfText(FormatBytes(file.size_bytes))).Append(" }");
                    fileLabels.Add(file);
                    fileHasPreview.Add(hasPrev);
                }
                if(m.reactions!=null && m.reactions.Length>0) {
                    rtf.Append(@"\line ");
                    foreach(var r in m.reactions) {
                        rtf.Append(@"{\highlight5\cf1\fs17  ").Append(RtfText(r.emoji + " " + r.count)).Append(" } ");
                    }
                }
            }
            if(count==0)rtf.Append(@"\pard\ql\cf2\fs20 No messages on this page.");
            // RichEdit applies the final paragraph's indent when it receives its paragraph mark.
            string value=rtf.Append(@"\par}").ToString();
            if(value==lastHistoryRtf)return;
            bool reading = preserveScroll && feed.IsHandleCreated && feed.TextLength > 0 &&
                feed.GetPositionFromCharIndex(feed.TextLength - 1).Y > feed.ClientSize.Height;
            var scroll = new Point();
            int start = feed.SelectionStart, length = feed.SelectionLength;
            if (reading) HistoryScroll(feed.Handle, 0x4dd, IntPtr.Zero, ref scroll); // EM_GETSCROLLPOS
            feed.Rtf=value;lastHistoryRtf=value;
            BindFileLabels(fileLabels, fileHasPreview);
            if (reading) {
                feed.Select(Math.Min(start, feed.TextLength), Math.Min(length, Math.Max(0, feed.TextLength - start)));
                HistoryScroll(feed.Handle, 0x4de, IntPtr.Zero, ref scroll); // EM_SETSCROLLPOS
            } else {
                feed.SelectionStart=before==long.MaxValue ? feed.TextLength : 0;
                feed.ScrollToCaret();
                if (before == long.MaxValue) SendMessage(feed.Handle, 0x115, new IntPtr(7), IntPtr.Zero); // WM_VSCROLL, SB_BOTTOM
            }
        }
        sealed partial class SettingsView : Form
        {
            readonly ChatForm app;
            readonly TableLayoutPanel rail=Stack(), page=Stack();
            readonly Panel scroll=new BufferedPanel { Dock=DockStyle.Fill, AutoScroll=true, Padding=Dpi.Pad(20,12,22,18) };
            readonly Label feedback=LabelFor("");
            readonly Dictionary<string,Button> links=new Dictionary<string,Button>();
            string active;
            string mediaPage="Microphone";
            internal Color Accent { get { return app.palette.Link; } }
            long selectedRole;
            int accessRequest;
            bool saving;
            bool dwmSurface;

            public SettingsView(ChatForm app,string first)
            {
                this.app=app; Font=app.Font; Text="Settings · Noise"; Icon=app.Icon;
                FormBorderStyle=FormBorderStyle.None; ShowInTaskbar=false; StartPosition=FormStartPosition.CenterParent;
                AutoScaleMode=AutoScaleMode.None; ClientSize=Dpi.Sz(680,500); Padding=Padding.Empty;
                DoubleBuffered=true;
                var layout=Grid(2,3);
                layout.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute,Dpi.S(152))); layout.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,100));
                layout.RowStyles.Add(new RowStyle(SizeType.Absolute,Dpi.S(50)));layout.RowStyles.Add(new RowStyle(SizeType.Percent,100));
                layout.RowStyles.Add(new RowStyle(SizeType.Absolute,Dpi.S(27)));
                var top=Grid(2,1); top.Tag="bar";top.Margin=Padding.Empty;top.Padding=Dpi.Pad(16,4,8,4);
                top.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,100)); top.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute,Dpi.S(38)));
                top.Controls.Add(app.WorkspaceLabel("Settings",true),0,0);
                var done=WindowButton("Close settings","\uE8BB");
                done.Click+=(s,e)=>Close();done.Size=Dpi.Sz(32,32);done.Dock=DockStyle.None;done.Anchor=AnchorStyles.Right;
                top.Controls.Add(done,1,0);CancelButton=done;
                layout.Controls.Add(top,0,0);layout.SetColumnSpan(top,2);
                var side=new BufferedPanel {Dock=DockStyle.Fill, Tag="rail",Padding=Dpi.Pad(10,8,8,10),Margin=Padding.Empty,AutoScroll=true};
                side.Controls.Add(rail); layout.Controls.Add(side,0,1); layout.SetRowSpan(side,2);
                if(app.currentMember!=null)AddLink("Profile");
                AddLink("Themes");
                if(app.currentMember!=null) {
                    AddLink("Voice & sharing");AddLink("Connection");
                    AddLink("Emojis");AddLink("Soundboard");
                    bool moderate=app.IsOwner || app.currentMember.rank=="moderator";
                    if(moderate)Append(rail,app.WorkspaceLabel("Server",false));
                    if(app.IsOwner){AddLink("Channels");AddLink("Sections");AddLink("Access");}
                    if(moderate)AddLink("Invites");
                }
                scroll.HandleCreated+=(s,e)=>ThemeScroll(scroll.Handle,app.palette);
                scroll.Controls.Add(page); layout.Controls.Add(scroll,1,1);
                feedback.AutoSize=false; feedback.Dock=DockStyle.Fill;feedback.Margin=Dpi.Pad(20,0,12,1);
                feedback.TextAlign=ContentAlignment.MiddleLeft;feedback.AccessibleName="Settings status";feedback.Tag="muted";
                layout.Controls.Add(feedback,1,2);
                Controls.Add(layout); FormClosing+=(s,e)=>{if(saving)e.Cancel=true;};
                Resize+=(s,e)=>{ if(!dwmSurface) RoundCorners(); };
                if(Motion.Enabled){Opacity=0;Shown+=(s,e)=>Motion.Reveal(this);}
                app.PaintControls(this,app.palette.Canvas);
                ShowPage(links.ContainsKey(first) ? first : app.currentMember!=null ? "Profile" : "Themes");
            }
            protected override void OnHandleCreated(EventArgs e) {
                base.OnHandleCreated(e);
                dwmSurface = ApplyDwmSurface(this, app.palette, false);
                if (!dwmSurface) { Padding = new Padding(1); RoundCorners(); }
            }
            void RoundCorners() {
                if(dwmSurface || Width<20||Height<20)return;
                using(var path=Rounded(new Rectangle(0,0,Width,Height),Dpi.S(18))) {
                    var previous=Region;Region=new Region(path);if(previous!=null)previous.Dispose();
                }
            }
            protected override void OnPaint(PaintEventArgs e) {
                base.OnPaint(e);
                if(dwmSurface || Width<20||Height<20)return;
                e.Graphics.SmoothingMode=SmoothingMode.AntiAlias;
                using(var path=Rounded(new Rectangle(0,0,Width-1,Height-1),Dpi.S(18)))
                using(var pen=new Pen(app.palette.Line)) e.Graphics.DrawPath(pen,path);
            }
            void AddLink(string name)
            {
                var b=ButtonFor(name); b.UseMnemonic=false; b.AutoSize=false; b.Height=Dpi.S(32); b.Dock=DockStyle.Top;
                b.TextAlign=ContentAlignment.MiddleLeft;b.Click+=(s,e)=>ShowPage(name); links[name]=b; Append(rail,b);
            }
            void ShowPage(string name)
            {
                if(active!=name)mediaPage="Microphone";
                accessRequest++; active=name; feedback.Text=""; scroll.AutoScrollPosition=Point.Empty;
                FreezeRedraw(scroll, true);
                FreezeRedraw(rail, true);
                scroll.SuspendLayout();
                page.SuspendLayout();
                try {
                    foreach(Control c in page.Controls.Cast<Control>().ToArray())c.Dispose();
                    page.RowStyles.Clear();page.RowCount=0;
                    foreach(var link in links)link.Value.Tag=link.Key==name ? "current-page":"switch";
                    var heading=app.WorkspaceLabel(name,true);heading.Font=new Font(Font.FontFamily,11.25f,FontStyle.Bold);Append(page,heading);
                    if(name=="Profile")Profile();
                    if(name=="Themes")Themes();
                    if(name=="Channels")Channels();
                    if(name=="Sections")Sections();
                    if(name=="Access")LoadAccess();
                    if(name=="Invites")InviteModeration();
                    if(name=="Connection")Connection();
                    if(name=="Voice & sharing")MediaPage();
                    if(name=="Emojis")LoadEmojis();
                    if(name=="Soundboard")LoadSoundboard();
                    app.PaintControls(page,app.palette.Canvas);
                    app.PaintControls(rail,app.palette.Rail);
                } finally {
                    page.ResumeLayout(true);
                    scroll.ResumeLayout(true);
                    FreezeRedraw(rail, false);
                    FreezeRedraw(scroll, false);
                }
            }
            void MediaPage() {
                var sections=new BufferedFlowPanel {AutoSize=true,Dock=DockStyle.Top,Margin=Dpi.Pad(0,0,0,8),AccessibleName="Voice and sharing categories"};
                foreach(string item in new[]{"Microphone","Playback","Screen sharing"}){
                    var b=ButtonFor(item);b.Tag=item==mediaPage?"media-selected":"media-tab";
                    b.AccessibleDescription=item==mediaPage?"Current category":null;
                    b.Margin=Dpi.Pad(0,0,4,0);b.Padding=Dpi.Pad(8,3,8,3);
                    b.Click+=(s,e)=>{if(mediaPage==item)return;mediaPage=item;ShowPage("Voice & sharing");
                        page.Controls.OfType<FlowLayoutPanel>().First().Controls.Cast<Button>().First(x=>x.Text==item).Focus();};
                    sections.Controls.Add(b);
                }
                Append(page,sections);
                if(mediaPage=="Microphone")Append(page,app.BuildVoiceFields());
                else if(mediaPage=="Playback")Append(page,app.PlaybackFields());
                else Append(page,app.ShareFields());
            }
            void Field(string name,Control c) {
                var input=c as TextBox;
                if(input!=null){app.EntryInput(page,name,input,false);return;}
                Append(page,app.WorkspaceLabel(name,false)); c.AccessibleName=name; c.Dock=DockStyle.Top; Append(page,c);
            }
            Button ActionButton(string name,bool primary) {
                var b=ButtonFor(name); b.Margin=Dpi.Pad(0,8,4,5);if(primary)b.Tag="primary";Append(page,b);return b;
            }
            void Save(Button b,Func<Task> write,string message) {
                b.Click+=(s,e)=>WriteSetting(write,message,()=>ShowPage(active),null);
            }
            async void WriteSetting(Func<Task> write,string message,Action success,Action rollback) {
                if(saving)return; saving=true; page.Enabled=rail.Enabled=false; feedback.Text="Saving…";
                try {
                    await write();
                    await app.RefreshHost();
                    if(!IsDisposed){success();feedback.Text=message;}
                }
                catch(SessionEnded ex){saving=false;Close();app.CloseMember();app.status.Text=ex.Message;}
                catch(Exception ex){if(!IsDisposed){if(rollback!=null)rollback();feedback.Text=ex.Message;}}
                finally{saving=false;if(!IsDisposed){page.Enabled=rail.Enabled=true;}}
            }
            static string NameOf(TextBox field) {
                string name=field.Text.Trim();
                if(name.Length==0){field.Focus();throw new ArgumentException("Enter a name.");}return name;
            }
            ComboBox SectionChoice(long? selected) {
                var combo=Choice("Section"); combo.Items.Add("No section");combo.Items.AddRange(app.sections);
                combo.SelectedItem=app.sections.FirstOrDefault(x=>x.section_id==selected);
                if(combo.SelectedIndex<0)combo.SelectedIndex=0;
                return combo;
            }
            static long? SectionId(ComboBox c) {var s=c.SelectedItem as ChannelSection;return s==null ? (long?)null : s.section_id;}
            void Profile()
            {
                var nickname=new TextBox {Text=app.currentMember.display_name,MaxLength=32};
                string currentBio=app.currentMember.bio??"";
                var bio=new TextBox {Text=currentBio,MaxLength=160,Multiline=true,Height=Dpi.S(64),AcceptsReturn=false};
                var picture=new ImagePicker(app,true);
                picture.Set(app.currentMember,null);Field("Avatar",picture);
                Field("Server nickname",nickname);
                Field("About me",bio);
                var saveProfile=ActionButton("Save profile",true);
                Action dirty=()=>{
                    bool changedImage=picture.Payload!=null && (picture.Payload.Length>0 || !String.IsNullOrEmpty(app.currentMember.avatar_hash));
                    bool changedBio=bio.Text.Trim()!=currentBio.Trim();
                    saveProfile.Enabled=nickname.Text.Trim().Length>0 && (nickname.Text.Trim()!=app.currentMember.display_name || changedImage || changedBio);
                };
                nickname.TextChanged+=(s,e)=>dirty();bio.TextChanged+=(s,e)=>dirty();picture.ImageChanged+=(s,e)=>dirty();dirty();
                Save(saveProfile,async()=>{
                    var patch=new Dictionary<string,object>{{"op","set_profile"}};
                    string name=NameOf(nickname);
                    if(name!=app.currentMember.display_name)patch["display_name"]=name;
                    if(picture.Payload!=null)patch["avatar_rgba"]=picture.Payload;
                    string nextBio=bio.Text.Trim();
                    if(nextBio!=currentBio.Trim())patch["bio"]=nextBio;
                    if(patch.Count>1)await app.client.Call<object>(app.membership,"account",patch);
                },"Profile saved.");
            }
            void Connection()
            {
                var server=DescribeServer(app.membership);
                if(server==null)return;
                Field("Current server",LabelFor(app.currentServerLabel.Text));
                if(app.currentServerLabel.Text!=server.Address)Field("Address",LabelFor(server.Address));
                var leave=ActionButton("Disconnect from server",false);
                Append(page,LabelFor("Your membership stays saved on this device."));
                leave.Click+=(s,e)=>{if(app.CanLeaveServer(this)){Close();app.CloseMember();}};
            }
            void Themes()
            {
                var cards=Grid(2,0);cards.Margin=Padding.Empty;cards.Dock=DockStyle.Top;cards.AutoSize=true;
                cards.AccessibleName="Theme";cards.AccessibleRole=AccessibleRole.Grouping;
                for(int c=0;c<2;c++)cards.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,50));
                Append(page,cards);
                var create=ActionButton("New theme",false);
                create.Click+=(s,e)=>{app.EditTheme(null,this);ShowPage("Themes");};
                var edit=ActionButton("Edit theme",false);
                edit.Visible=app.appearance.Themes.Any(t=>t.Name==app.appearance.Selected);
                edit.Click+=(s,e)=>{app.EditTheme(app.appearance.Themes.First(t=>t.Name==app.appearance.Selected),this);ShowPage("Themes");};
                int index=0;
                foreach(string name in builtIns.Concat(app.appearance.Themes.Select(t=>t.Name))) {
                    var custom=app.appearance.Themes.FirstOrDefault(t=>t.Name==name);
                    var card=new ThemeCard(app,name,Palette.For(name,custom));
                    card.TabIndex=index;card.Checked=app.appearance.Selected==name;
                    if(index%2==0){cards.RowCount++;cards.RowStyles.Add(new RowStyle(SizeType.Absolute,Dpi.S(98)));}
                    cards.Controls.Add(card,index%2,index/2);index++;
                    card.CheckedChanged+=(s,e)=>{
                        if(!card.Checked)return;
                        app.ApplyTheme(card.Text,true);ThemeScroll(scroll.Handle,app.palette);
                        if(IsHandleCreated) ApplyDwmSurface(this,app.palette,false);
                        app.PaintControls(this,app.palette.Canvas);edit.Visible=custom!=null;
                        Invalidate(true);
                    };
                }
            }
            async void LoadEmojis()
            {
                int request = accessRequest;
                var hint = LabelFor("Upload PNG, WebP, or GIF emojis usable as :name: in chat.");
                hint.Tag = "muted"; hint.MaximumSize = new Size(Dpi.S(460), 0); hint.Margin = Dpi.Pad(0, 0, 0, 8);
                Append(page, hint);
                bool isMod = app.currentMember != null && (app.currentMember.rank == "owner" || app.currentMember.rank == "moderator");
                if (isMod) {
                    var codeInput = new TextBox { MaxLength = 32 };
                    Field("Shortcode (letters, numbers, underscore)", codeInput);
                    var addBtn = ActionButton("Choose image & add emoji…", true);
                    addBtn.Click += async (s, e) => {
                        string code = codeInput.Text.Trim();
                        if (code.Length < 2 || !System.Text.RegularExpressions.Regex.IsMatch(code, "^[A-Za-z0-9_]{2,32}$")) {
                            feedback.Text = "Enter a 2–32 character shortcode using letters, numbers, or _.";
                            codeInput.Focus(); return;
                        }
                        using (var ofd = new OpenFileDialog { Title = "Choose emoji image (max 256 KB)", Filter = "Images (*.png;*.webp;*.gif)|*.png;*.webp;*.gif" }) {
                            if (ofd.ShowDialog(this) != DialogResult.OK) return;
                            try {
                                byte[] bytes = File.ReadAllBytes(ofd.FileName);
                                if (bytes.Length == 0 || bytes.Length > 256 * 1024) { feedback.Text = "Emoji file must be 256 KB or smaller."; return; }
                                string ext = Path.GetExtension(ofd.FileName).ToLowerInvariant();
                                string ct = ext == ".gif" ? "image/gif" : ext == ".webp" ? "image/webp" : "image/png";
                                feedback.Text = "Uploading emoji…";
                                await app.client.Call<object>(app.membership, "account", new { op = "create_emoji", name = code, content_type = ct, data_b64 = Convert.ToBase64String(bytes) });
                                if (!IsDisposed && request == accessRequest) { ShowPage("Emojis"); feedback.Text = "Emoji :" + code + ": added."; }
                            } catch (Exception ex) { if (!IsDisposed) feedback.Text = ex.Message; }
                        }
                    };
                }
                try {
                    var res = await app.client.Call<EmojiListReply>(app.membership, "account", new { op = "list_emojis" });
                    if (IsDisposed || request != accessRequest) return;
                    var list = res != null && res.emojis != null ? res.emojis : new ServerEmoji[0];
                    app.serverEmojis = list;
                    FreezeRedraw(scroll, true);
                    page.SuspendLayout();
                    try {
                        if (list.Length == 0) {
                            var empty = LabelFor("No custom emojis yet."); empty.Tag = "muted"; empty.Margin = Dpi.Pad(0, 8, 0, 0);
                            Append(page, empty);
                        } else {
                            Append(page, app.WorkspaceLabel("Server emojis (" + list.Length + ")", false));
                            foreach (var em in list) {
                                var item = em;
                                var row = new BufferedTablePanel { ColumnCount = isMod ? 2 : 1, RowCount = 1, AutoSize = true, Dock = DockStyle.Top, Padding = Dpi.Pad(10, 6, 10, 6), Margin = Dpi.Pad(0, 0, 0, 6), Tag = "card" };
                                row.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
                                if (isMod) row.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
                                var lbl = LabelFor(":" + item.name + ":"); lbl.Margin = Padding.Empty; lbl.TextAlign = ContentAlignment.MiddleLeft;
                                row.Controls.Add(lbl, 0, 0);
                                if (isMod) {
                                    var del = ButtonFor("Delete"); del.Tag = "danger"; del.Margin = Padding.Empty;
                                    del.Click += async (s, e) => {
                                        try {
                                            await app.client.Call<object>(app.membership, "account", new { op = "delete_emoji", emoji_id = item.emoji_id });
                                            if (!IsDisposed && request == accessRequest) { ShowPage("Emojis"); feedback.Text = "Emoji deleted."; }
                                        } catch (Exception ex) { if (!IsDisposed) feedback.Text = ex.Message; }
                                    };
                                    row.Controls.Add(del, 1, 0);
                                }
                                Append(page, row);
                            }
                        }
                        app.PaintControls(page, app.palette.Canvas);
                    } finally {
                        page.ResumeLayout(true);
                        FreezeRedraw(scroll, false);
                    }
                } catch (SessionEnded ex) { if (!IsDisposed) { Close(); app.CloseMember(); app.status.Text = ex.Message; } }
                  catch (Exception ex) { if (!IsDisposed && request == accessRequest) feedback.Text = ex.Message; }
            }
            async void LoadSoundboard()
            {
                int request = accessRequest;
                var hint = LabelFor("Upload any WAV audio clip (no duration limit). Clips stream live into voice channels.");
                hint.Tag = "muted"; hint.MaximumSize = new Size(Dpi.S(460), 0); hint.Margin = Dpi.Pad(0, 0, 0, 8);
                Append(page, hint);
                var uploadBtn = ActionButton("Upload WAV clip…", true);
                uploadBtn.Click += async (s, e) => {
                    await app.UploadSoundboardWavAsync();
                    if (!IsDisposed && request == accessRequest) { ShowPage("Soundboard"); feedback.Text = app.status.Text; }
                };
                try {
                    var res = await app.client.Call<SoundboardListReply>(app.membership, "account", new { op = "list_soundboard" });
                    if (IsDisposed || request != accessRequest) return;
                    var clips = res != null && res.clips != null ? res.clips : new SoundboardClip[0];
                    app.soundboardClips = clips;
                    bool isMod = app.currentMember != null && (app.currentMember.rank == "owner" || app.currentMember.rank == "moderator");
                    FreezeRedraw(scroll, true);
                    page.SuspendLayout();
                    try {
                        if (clips.Length == 0) {
                            var empty = LabelFor("No soundboard clips yet. Upload one above!"); empty.Tag = "muted"; empty.Margin = Dpi.Pad(0, 8, 0, 0);
                            Append(page, empty);
                        } else {
                            Append(page, app.WorkspaceLabel("Clips (" + clips.Length + ")", false));
                            foreach (var clip in clips) {
                                var c = clip;
                                int secs = (int)Math.Max(0, Math.Round(c.duration_ms / 1000.0));
                                string dur = secs >= 60 ? (secs / 60) + ":" + (secs % 60).ToString("00") : secs + "s";
                                bool canDelete = isMod || c.uploaded_by == app.ownMemberId;
                                var row = new BufferedTablePanel { ColumnCount = 2, RowCount = 1, AutoSize = true, Dock = DockStyle.Top, Padding = Dpi.Pad(10, 6, 10, 6), Margin = Dpi.Pad(0, 0, 0, 6), Tag = "card" };
                                row.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
                                row.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
                                var lbl = LabelFor((c.emoji ?? "🔊") + "  " + c.name + "  ·  " + dur);
                                lbl.Margin = Padding.Empty; lbl.TextAlign = ContentAlignment.MiddleLeft;
                                row.Controls.Add(lbl, 0, 0);
                                var acts = new BufferedFlowPanel { AutoSize = true, WrapContents = false, Margin = Padding.Empty };
                                if (app.voiceConnected && app.mediaRoom != null) {
                                    var play = ButtonFor("Play"); play.Margin = Dpi.Pad(0, 0, 4, 0);
                                    play.Click += async (s, e) => {
                                        try { await app.client.Call<object>(app.membership, "soundboard", new { op = "play", channel_id = app.mediaRoom.channel_id, clip_id = c.clip_id }); }
                                        catch (Exception ex) { if (!IsDisposed) feedback.Text = ex.Message; }
                                    };
                                    acts.Controls.Add(play);
                                }
                                if (canDelete) {
                                    var del = ButtonFor("Delete"); del.Tag = "danger"; del.Margin = Padding.Empty;
                                    del.Click += async (s, e) => {
                                        try {
                                            await app.client.Call<object>(app.membership, "account", new { op = "delete_soundboard", clip_id = c.clip_id });
                                            if (!IsDisposed && request == accessRequest) { ShowPage("Soundboard"); feedback.Text = "Clip deleted."; }
                                        } catch (Exception ex) { if (!IsDisposed) feedback.Text = ex.Message; }
                                    };
                                    acts.Controls.Add(del);
                                }
                                row.Controls.Add(acts, 1, 0);
                                Append(page, row);
                            }
                        }
                        app.PaintControls(page, app.palette.Canvas);
                    } finally {
                        page.ResumeLayout(true);
                        FreezeRedraw(scroll, false);
                    }
                } catch (SessionEnded ex) { if (!IsDisposed) { Close(); app.CloseMember(); app.status.Text = ex.Message; } }
                  catch (Exception ex) { if (!IsDisposed && request == accessRequest) feedback.Text = ex.Message; }
            }
            async void LoadAccess()
            {
                int request=accessRequest;
                try {
                    var found=await app.client.Call<RolesReply>(app.membership,"account",new {op="list_roles"});
                    if(IsDisposed || request!=accessRequest)return;
                    FreezeRedraw(scroll, true);
                    page.SuspendLayout();
                    try {
                        var name=new TextBox {MaxLength=32}; Field("New role name",name);
                        Save(ActionButton("Create role",true),async()=>{
                            var role=await app.client.Call<ServerRole>(app.membership,"account",new {op="create_role",name=NameOf(name)});
                            selectedRole=role.role_id;
                        },"Role created.");
                        if(found.roles.Length>0)BuildRoleEditor(found.roles);
                        app.PaintControls(page,app.palette.Canvas);
                    } finally {
                        page.ResumeLayout(true);
                        FreezeRedraw(scroll, false);
                    }
                }catch(SessionEnded ex){if(!IsDisposed){Close();app.CloseMember();app.status.Text=ex.Message;}}
                 catch(Exception ex){if(!IsDisposed && request==accessRequest)feedback.Text=ex.Message;}
            }
            void BuildRoleEditor(ServerRole[] roles)
            {
                var select=Choice("Access role"); select.Items.AddRange(roles);
                select.SelectedItem=roles.FirstOrDefault(r=>r.role_id==selectedRole)??roles[0];
                Field("Access role",select);
                var member=Choice("Member"); member.Items.AddRange(app.directory.Values.OrderBy(m=>m.display_name).ToArray());
                member.SelectedIndex=0;Field("Member",member);
                var membership=ActionButton("Add member to role",false);
                var channel=Choice("Private channel");
                channel.Items.AddRange(app.availableChannels.Where(c=>c.@private).ToArray());
                if(channel.Items.Count>0)channel.SelectedIndex=0;
                Field("Private channel",channel);
                var grant=ActionButton("Grant channel access",false);
                Action update=()=>{
                    var role=(ServerRole)select.SelectedItem;
                    var user=(Member)member.SelectedItem; var target=channel.SelectedItem as Channel;
                    selectedRole=role.role_id;
                    membership.Text=role.member_ids.Contains(user.member_id) ? "Remove member from role" : "Add member to role";
                    grant.Enabled=target!=null;
                    grant.Text=target!=null && role.channel_ids.Contains(target.channel_id) ? "Revoke channel access" : "Grant channel access";
                };
                select.SelectedIndexChanged+=(s,e)=>update(); member.SelectedIndexChanged+=(s,e)=>update();
                channel.SelectedIndexChanged+=(s,e)=>update();update();
                Save(membership,()=>{
                    var role=(ServerRole)select.SelectedItem;long id=((Member)member.SelectedItem).member_id;
                    return app.client.Call<object>(app.membership,"account",new {
                        op=role.member_ids.Contains(id)?"unassign_role":"assign_role",role_id=role.role_id,member_id=id});
                },"Role membership updated.");
                Save(grant,()=>{
                    var role=(ServerRole)select.SelectedItem;long id=((Channel)channel.SelectedItem).channel_id;
                    return app.client.Call<object>(app.membership,"account",new {
                        op=role.channel_ids.Contains(id)?"revoke_channel":"grant_channel",role_id=role.role_id,channel_id=id});
                },"Channel access updated.");
            }
            void Sections()
            {
                if(app.sections.Length>0) {
                    var existing=new ListBox {IntegralHeight=false,Height=Math.Min(Dpi.S(130),app.sections.Length*Dpi.S(23)+Dpi.S(10))};
                    existing.Items.AddRange(app.sections);Field("Server sections",existing);
                }
                var name=new TextBox {MaxLength=64}; Field("New section name",name);
                Save(ActionButton("Create section",true),()=>app.client.Call<object>(app.membership,"account",
                    new {op="create_section",name=NameOf(name)}),"Section created.");
            }
            void Channels()
            {
                var name=new TextBox {MaxLength=64};Field("Channel name",name);
                var kind=Choice("Type");kind.Items.AddRange(new[]{"Text","Voice"});kind.SelectedIndex=0;
                var section=SectionChoice(null);
                var pair=Grid(2,2);pair.AutoSize=true;pair.Margin=Padding.Empty;pair.Dock=DockStyle.Top;
                pair.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,50));pair.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,50));
                pair.Controls.Add(app.WorkspaceLabel("Type",false),0,0);pair.Controls.Add(app.WorkspaceLabel("Section",false),1,0);
                pair.Controls.Add(kind,0,1);pair.Controls.Add(section,1,1);Append(page,pair);
                var art=new ImagePicker(app,false); art.Set(null,new Channel {kind="text"});Field("Channel icon",art);art.AccessibleName="New channel icon";
                var restricted=new ThemedCheck {Text="Private channel",AutoSize=true};Append(page,restricted);
                kind.SelectedIndexChanged+=(s,e)=>art.SetKind(kind.SelectedIndex==0?"text":"voice");
                Save(ActionButton("Create channel",true),()=>{
                    var command=new Dictionary<string,object>{{"op","create_channel"},{"name",NameOf(name)},
                        {"kind",kind.SelectedIndex==0 ? "text":"voice"},{"private",restricted.Checked},{"section_id",SectionId(section)}};
                    if(!String.IsNullOrEmpty(art.Payload))command["icon_rgba"]=art.Payload;
                    return app.client.Call<object>(app.membership,"account",command);
                },"Channel created.");
                if(app.availableChannels.Length==0)return;
                Append(page,app.WorkspaceLabel("Manage a channel",true));
                var channels=Choice("Channel to edit");channels.Items.AddRange(app.availableChannels);channels.SelectedIndex=0;
                Field("Channel to edit",channels);
                Channel first=(Channel)channels.SelectedItem; var move=SectionChoice(first.section_id);Field("Move to section",move);
                var selectedIcon=new ImagePicker(app,false);selectedIcon.Set(null,first);Field("Channel icon",selectedIcon);
                Func<Channel> current=()=>app.availableChannels.FirstOrDefault(c=>c.channel_id==((Channel)channels.SelectedItem).channel_id);
                Action sync=()=>{
                    var c=current();if(c==null){ShowPage("Channels");return;}
                    move.SelectedItem=app.sections.FirstOrDefault(x=>x.section_id==c.section_id);
                    if(move.SelectedIndex<0)move.SelectedIndex=0;
                    selectedIcon.Set(null,c);
                };
                channels.SelectedIndexChanged+=(s,e)=>sync();
                move.SelectionChangeCommitted+=(s,e)=>{
                    var c=current();var destination=SectionId(move);
                    if(c==null || c.section_id==destination)return;
                    WriteSetting(()=>app.client.Call<object>(app.membership,"account",
                        new {op="set_channel_section",channel_id=c.channel_id,section_id=destination}),"Channel moved.",sync,sync);
                };
                selectedIcon.ImageChanged+=(s,e)=>{
                    var c=current();if(c==null)return;
                    string image=selectedIcon.Payload;
                    WriteSetting(()=>app.client.Call<object>(app.membership,"account",
                        new {op="set_channel_icon",channel_id=c.channel_id,rgba=image}),"Channel icon updated.",sync,sync);
                };
            }
        }
        sealed class ThemeCard : RadioButton
        {
            readonly ChatForm app;
            readonly Palette sample;
            readonly Palette systemLight,systemDark;
            public ThemeCard(ChatForm app,string name,Palette sample) {
                this.app=app;this.sample=sample;Text=AccessibleName=name;
                if(name=="System"){
                    systemLight=Palette.For("Light",null);systemDark=Palette.For("Dark",null);
                    AccessibleDescription="Follow this device’s light or dark appearance";
                }
                Appearance=System.Windows.Forms.Appearance.Button;AutoSize=false;Dock=DockStyle.Fill;
                Margin=Dpi.Pad(0,0,9,9);Cursor=Cursors.Hand;
                SetStyle(ControlStyles.UserPaint|ControlStyles.OptimizedDoubleBuffer,true);
            }
            static void Shape(Graphics g,Rectangle bounds,Color fill,int radius, Color? stroke) {
                using(var shape=Rounded(bounds,radius*2))using(var brush=new SolidBrush(fill)){
                    g.FillPath(brush,shape);
                    if(stroke.HasValue)using(var pen=new Pen(stroke.Value))g.DrawPath(pen,shape);
                }
            }
            protected override void OnPaint(PaintEventArgs e) {
                if(Width<Dpi.S(60)||Height<Dpi.S(70))return;
                var g=e.Graphics;var p=app.palette;g.SmoothingMode=SmoothingMode.AntiAlias;g.Clear(Parent.BackColor);
                Shape(g,new Rectangle(Dpi.S(2),Dpi.S(2),Width-Dpi.S(5),Height-Dpi.S(5)),p.Raised,Dpi.S(8),Checked?p.Link:p.Line);
                if(Focused && ShowFocusCues)ControlPaint.DrawFocusRectangle(g,new Rectangle(Dpi.S(5),Dpi.S(5),Width-Dpi.S(11),Height-Dpi.S(11)),p.Text,p.Raised);
                int x=Dpi.S(11),y=Dpi.S(11),w=Width-Dpi.S(22),h=Dpi.S(48);
                if(systemLight!=null){
                    int gap=Dpi.S(4), half=(w-gap)/2;
                    DrawSample(g,x,y,half,h,systemLight);DrawSample(g,x+half+gap,y,w-half-gap,h,systemDark);
                }else DrawSample(g,x,y,w,h,sample);
                var caption=new Rectangle(x,y+h+Dpi.S(3),w-Dpi.S(20),Height-y-h-Dpi.S(8));
                TextRenderer.DrawText(g,Text,Font,caption,p.Text,TextFormatFlags.NoPadding|TextFormatFlags.VerticalCenter|TextFormatFlags.EndEllipsis);
                if(Checked)using(var pen=new Pen(p.Link,Dpi.Sf(2f))){
                    int dx=Width-Dpi.S(27),dy=caption.Top+caption.Height/2;g.DrawLines(pen,new[]{new Point(dx,dy),new Point(dx+Dpi.S(3),dy+Dpi.S(3)),new Point(dx+Dpi.S(10),dy-Dpi.S(4))});
                }
            }
            static void DrawSample(Graphics g,int x,int y,int w,int h,Palette sample) {
                var rect=new Rectangle(x,y,w,h);
                using(var clip=Rounded(rect,Dpi.S(8))){
                    var state=g.Save();g.SetClip(clip);
                    using(var body=new SolidBrush(sample.Canvas))g.FillRectangle(body,rect);
                    using(var side=new SolidBrush(sample.Bar))g.FillRectangle(side,x,y,w*24/100,h);
                    g.Restore(state);
                    using(var pen=new Pen(sample.Line))g.DrawPath(pen,clip);
                }
                int[] left={5,5,29,29,29},top={11,21,11,23,33},width={14,14,28,55,37};
                var faded=Palette.Mix(sample.Canvas,sample.Text,.24);
                Color[] ink={sample.Accent,Palette.Mix(sample.Bar,sample.Text,.28),Palette.Mix(sample.Canvas,sample.Text,.62),faded,faded};
                int barH=Dpi.S(4), barR=Dpi.S(2);
                for(int i=0;i<ink.Length;i++)Shape(g,new Rectangle(x+w*left[i]/100,y+Dpi.S(top[i]),w*width[i]/100,barH),ink[i],barR,null);
            }
        }
        sealed class ImagePicker : TableLayoutPanel
        {
            readonly ChatForm app;
            readonly bool avatar;
            readonly PictureBox preview=new PictureBox {Size=Dpi.Sz(40,40),Margin=Dpi.Pad(0,0,9,0)};
            readonly Label error=LabelFor("");
            readonly Button clear=ButtonFor("Use default");
            Bitmap replacement;
            Member member;Channel channel;
            public string Payload {get;private set;}
            public event EventHandler ImageChanged;
            public ImagePicker(ChatForm app,bool avatar) {
                this.app=app;this.avatar=avatar;AutoSize=true; Dock=DockStyle.Top;
                var pick=ButtonFor("Choose image…");
                preview.AccessibleName=avatar?"Avatar preview":"Channel icon preview"; preview.Paint+=Draw;
                pick.Click+=(s,e)=>ChooseFile();clear.Click+=(s,e)=>Change("",null);
                ColumnCount=2;RowCount=2;Margin=Padding.Empty;AutoSizeMode=AutoSizeMode.GrowAndShrink;
                RowStyles.Add(new RowStyle(SizeType.AutoSize));RowStyles.Add(new RowStyle(SizeType.AutoSize));
                ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));ColumnStyles.Add(new ColumnStyle(SizeType.Percent,100));
                var actions=new BufferedFlowPanel {AutoSize=true,AutoSizeMode=AutoSizeMode.GrowAndShrink,Dock=DockStyle.Top,Margin=Padding.Empty};
                actions.Controls.Add(pick);actions.Controls.Add(clear);
                Controls.Add(preview,0,0);SetRowSpan(preview,2);Controls.Add(actions,1,0);
                error.AutoSize=true;error.Anchor=AnchorStyles.Left|AnchorStyles.Top;error.Tag="muted";error.Margin=Dpi.Pad(0,0,0,3);Controls.Add(error,1,1);
            }
            public void Set(Member m,Channel c) {member=m;channel=c;Change(null,null);}
            public void SetKind(string kind) {if(channel!=null){channel.kind=kind;preview.Invalidate();}}
            void Change(string value,Bitmap image) {
                if(replacement!=null)replacement.Dispose();replacement=image;
                Payload=value;preview.Invalidate();
                string savedHash=avatar ? (member==null?null:member.avatar_hash) : (channel==null?null:channel.icon_hash);
                clear.Enabled=image!=null || (value==null && !String.IsNullOrEmpty(savedHash));
                error.Text=(clear.Enabled ? "Custom " : "Using default ")+(avatar ? "avatar" : "icon");
                if(value!=null && ImageChanged!=null)ImageChanged(this,EventArgs.Empty);
            }
            protected override void Dispose(bool disposing) {
                if(disposing && replacement!=null){replacement.Dispose();replacement=null;}
                base.Dispose(disposing);
            }
            void Draw(object sender,PaintEventArgs e) {
                var bounds=preview.ClientRectangle;
                bounds.Width--;bounds.Height--;
                e.Graphics.SmoothingMode=SmoothingMode.AntiAlias;
                using(var path=Rounded(bounds,Dpi.S(12)))
                using(var fill=new SolidBrush(app.palette.Raised))
                using(var pen=new Pen(app.palette.Line)){e.Graphics.FillPath(fill,path);e.Graphics.DrawPath(pen,path);}
                int pad=-Dpi.S(5);
                bounds.Inflate(pad,pad);
                if(replacement!=null){e.Graphics.DrawImage(replacement,bounds);return;}
                if(avatar && member!=null) app.DrawAvatar(e.Graphics,bounds,Payload=="" ?
                    new Member {member_id=member.member_id,display_name=member.display_name}:member);
                else if(channel!=null)app.DrawChannelIcon(e.Graphics,bounds,Payload=="" ?
                    new Channel {channel_id=channel.channel_id,kind=channel.kind}:channel);
            }
            public void LoadImage(string path) {
                using(var source=File.OpenRead(path)){
                    if(source.Length>8*1024*1024)throw new IOException("Choose an image smaller than 8 MiB.");
                    using(var original=Image.FromStream(source,false,true)) {
                        if((long)original.Width*original.Height>32*1024*1024)throw new IOException("Choose a smaller image.");
                        var resized=new Bitmap(32,32,PixelFormat.Format32bppArgb);
                        try{
                            int side=Math.Min(original.Width,original.Height);
                            using(var g=Graphics.FromImage(resized)){
                                g.InterpolationMode=InterpolationMode.HighQualityBicubic;
                                g.PixelOffsetMode=PixelOffsetMode.HighQuality;
                                g.DrawImage(original,new Rectangle(0,0,32,32),(original.Width-side)/2,(original.Height-side)/2,side,side,GraphicsUnit.Pixel);
                            }
                            Change(ToRgba(resized),resized);
                        }catch{resized.Dispose();throw;}
                    }
                }
            }
            void ChooseFile() {
                using(var dialog=new OpenFileDialog {Filter="Images|*.png;*.jpg;*.jpeg;*.bmp",Title=avatar?"Choose avatar":"Choose channel icon"}) {
                    if(dialog.ShowDialog(FindForm())!=DialogResult.OK)return;
                    try{LoadImage(dialog.FileName);}catch(Exception ex){
                        error.Text=ex is IOException ? ex.Message:"This image could not be opened.";
                        error.Visible=true;
                    }
                }
            }
        }
        void OpenSettings(string pageName) {
            if(settingsOpen || busy || (membership==null && pageName!="Themes"))return;
            settingsOpen=true;
            try {
                using(var dialog=new SettingsView(this,pageName))ShowWorkspaceDialog(dialog);
            }
            finally{settingsOpen=false;}
        }
        void ShowWorkspaceDialog(Form dialog) {
            dialog.HandleCreated += (s, e) => ApplyDwmSurface(dialog, palette, false);
            if (dialog.IsHandleCreated) ApplyDwmSurface(dialog, palette, false);
            var bounds = RectangleToScreen(ClientRectangle);
            using(var backdrop=new Form {FormBorderStyle=FormBorderStyle.None,ShowInTaskbar=false,StartPosition=FormStartPosition.Manual,
                Bounds=bounds,BackColor=Color.Black,Opacity=.46}) {
                backdrop.MouseDown += (s, e) => { if (!dialog.IsDisposed && dialog.Visible) dialog.Close(); };
                backdrop.Show(this);
                dialog.ShowDialog(backdrop);
            }
        }
    }
}
