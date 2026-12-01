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
        readonly Button settingsButton = ButtonFor("Settings"), adminButton = ButtonFor("Server settings");
        readonly Label noStreams = LabelFor("No live streams");
        readonly PictureBox identityAvatar = new PictureBox { Size = new Size(32,32), Anchor=AnchorStyles.Left, AccessibleName="Your avatar" };
        ChannelSection[] sections = new ChannelSection[0];
        Channel[] availableChannels = new Channel[0];
        Dictionary<long,Member> directory = new Dictionary<long,Member>();
        readonly Dictionary<string,Bitmap> images = new Dictionary<string,Bitmap>();
        readonly Dictionary<string,string> rtfAvatars = new Dictionary<string,string>();
        Member currentMember;
        bool settingsOpen;
        string navSignature, lastHistoryRtf;
        bool IsOwner { get { return currentMember != null && currentMember.rank == "owner"; } }

        Label WorkspaceLabel(string text, bool headingStyle)
        {
            var label = LabelFor(text);
            label.Font = new Font(Font.FontFamily, headingStyle ? 13f : 9f, FontStyle.Bold);
            label.Margin = new Padding(0,headingStyle ? 5 : 12,0,6);
            if (!headingStyle) label.Tag = "muted";
            return label;
        }
        Control BuildNavigation()
        {
            var side = Grid(1,5);
            side.Tag="rail"; side.Padding=new Padding(12,10,12,10); side.Margin=Padding.Empty;
            side.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,100));
            side.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            side.RowStyles.Add(new RowStyle(SizeType.Percent,100));
            for(int i=2;i<5;i++) side.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            side.Controls.Add(WorkspaceLabel("Channels",true),0,0);
            channels.Dock=DockStyle.Fill; channels.ShowLines=false; channels.ShowRootLines=false;
            channels.HideSelection=false; channels.FullRowSelect=true; channels.Indent=10; channels.ItemHeight=32;
            channels.AccessibleName="Channels grouped by section"; channels.DrawMode=TreeViewDrawMode.OwnerDrawAll;
            channels.DrawNode+=DrawChannel;
            side.Controls.Add(channels,0,1);
            adminButton.Tag="switch"; adminButton.Dock=DockStyle.Fill; adminButton.TextAlign=ContentAlignment.MiddleLeft;
            adminButton.Visible=false; adminButton.Click+=(s,e)=>OpenSettings("Channels");
            side.Controls.Add(adminButton,0,2);
            var me=Grid(2,1); me.AutoSize=true; me.Padding=new Padding(0,8,0,0);
            me.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute,38)); me.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,100));
            identityAvatar.Paint+=(s,e)=>DrawAvatar(e.Graphics,identityAvatar.ClientRectangle,currentMember);
            identity.AutoEllipsis=true; identity.AutoSize=false; identity.Dock=DockStyle.Fill;
            identity.TextAlign=ContentAlignment.MiddleLeft; identity.Font=new Font(Font,FontStyle.Bold);
            me.Controls.Add(identityAvatar,0,0); me.Controls.Add(identity,1,0); side.Controls.Add(me,0,3);
            settingsButton.Tag="switch"; settingsButton.TextAlign=ContentAlignment.MiddleLeft; settingsButton.Dock=DockStyle.Fill;
            settingsButton.Click+=(s,e)=>OpenSettings("Profile"); side.Controls.Add(settingsButton,0,4);
            return side;
        }
        static void RoomAction(Button button) {
            button.Dock=DockStyle.Top; button.Margin=new Padding(0,2,0,4); button.Padding=new Padding(6,4,6,4);
        }
        Control BuildRoomPanel()
        {
            var scroll=new Panel { Dock=DockStyle.Fill, AutoScroll=true, Tag="rail", Padding=new Padding(14,10,14,10) };
            var box=Stack(); scroll.Controls.Add(box);
            Append(box,WorkspaceLabel("Room",true));
            voiceRooms.Margin=new Padding(0,3,0,6); Append(box,voiceRooms);
            roomCount.Margin=new Padding(0,4,0,4); Append(box,roomCount);
            people.DrawMode=DrawMode.OwnerDrawFixed; people.ItemHeight=30; people.DrawItem+=DrawPerson;
            people.Visible=false; people.Dock=DockStyle.Top; Append(box,people);
            BuildRoomMedia(box);
            Append(box,WorkspaceLabel("Live streams",false)); noStreams.Tag="muted"; noStreams.Margin=new Padding(0,3,0,8);
            Append(box,noStreams); streams.Dock=DockStyle.Top; streams.Visible=false; Append(box,streams);
            RoomAction(watch); RoomAction(stopWatch); watch.Visible=stopWatch.Visible=false;
            Append(box,watch); Append(box,stopWatch); playbackStatus.Tag="muted";
            playbackStatus.Visible=false; playbackStatus.TextChanged+=(s,e)=>playbackStatus.Visible=playbackStatus.Text.Length>0;
            Append(box,playbackStatus);
            return scroll;
        }
        void DrawChannel(object sender, DrawTreeNodeEventArgs e)
        {
            if(palette==null || e.Bounds.Height<1) return;
            var channel=e.Node.Tag as Channel;
            bool chosen=channels.SelectedNode==e.Node;
            int x=e.Node.Level==0 ? 3 : 13, y=e.Bounds.Top;
            var row=new Rectangle(0,y,channels.ClientSize.Width,e.Bounds.Height);
            using(var brush=new SolidBrush(chosen ? palette.Raised : channels.BackColor)) e.Graphics.FillRectangle(brush,row);
            if(channel!=null) {
                DrawChannelIcon(e.Graphics,new Rectangle(x,y+(row.Height-20)/2,20,20),channel);
                x+=27;
            } else {
                TextRenderer.DrawText(e.Graphics,e.Node.IsExpanded ? "\u2304" : "\u203a",Font,new Rectangle(x,y,16,row.Height),
                    palette.Muted,TextFormatFlags.VerticalCenter|TextFormatFlags.NoPadding);
                x+=18;
            }
            TextRenderer.DrawText(e.Graphics,e.Node.Text,channels.Font,new Rectangle(x,y,Math.Max(1,row.Width-x-4),row.Height),
                channel==null ? palette.Muted : palette.Text, TextFormatFlags.EndEllipsis|TextFormatFlags.VerticalCenter|TextFormatFlags.SingleLine|TextFormatFlags.NoPrefix);
            if(chosen && channels.Focused) ControlPaint.DrawFocusRectangle(e.Graphics,Rectangle.Inflate(row,-1,-1),palette.Muted,channels.BackColor);
        }
        void RefreshChannelTree(ChannelReply listing, Channel current)
        {
            // Keep selection, expansion and scroll positions during periodic presence refresh.
            string signature=new System.Web.Script.Serialization.JavaScriptSerializer().Serialize(new {
                sections=sections.Select(s=>new {s.section_id,s.name}),
                channels=listing.channels.Where(c=>c.accessible).Select(c=>new {c.channel_id,c.name,c.kind,c.section_id,c.icon_hash})
            });
            if(signature==navSignature) {
                // Voice ComboBox and tree are rebuilt from separate deserializations; resolve by ID on use.
                return;
            }
            var collapsed=new HashSet<string>(channels.Nodes.Cast<TreeNode>().Where(n=>n.Tag==null && !n.IsExpanded).Select(n=>n.Name));
            var selectedChannel=channels.SelectedNode==null ? null : channels.SelectedNode.Tag as Channel;
            long active=selectedChannel==null ? (current==null ? 0 : current.channel_id) : selectedChannel.channel_id;
            channels.Nodes.Clear();
            Action<TreeNodeCollection,IEnumerable<Channel>> add=(nodes,items)=>{
                foreach(var c in items) {
                    var n=nodes.Add(c.name); n.Tag=c;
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
            navSignature=signature;
        }
        static string ImageKey(bool member,long id,string hash) {
            return (member ? "m" : "c")+id+"/"+hash;
        }
        Bitmap SavedImage(bool member,long id,string hash) {
            Bitmap found; return hash!=null && images.TryGetValue(ImageKey(member,id,hash),out found) ? found : null;
        }
        async Task RefreshWorkspaceImages()
        {
            var wanted=new Dictionary<string,object>();
            foreach(var m in directory.Values.OrderByDescending(m=>m.member_id==ownMemberId))
                if(!String.IsNullOrEmpty(m.avatar_hash))
                    wanted[ImageKey(true,m.member_id,m.avatar_hash)]=new {op="get_member_avatar",member_id=m.member_id};
            foreach(var c in availableChannels.Where(c=>c.accessible && !String.IsNullOrEmpty(c.icon_hash)))
                wanted[ImageKey(false,c.channel_id,c.icon_hash)]=new {op="get_channel_icon",channel_id=c.channel_id};
            foreach(var key in images.Keys.Where(key=>!wanted.ContainsKey(key)).ToArray()) {
                images[key].Dispose(); images.Remove(key);
            }
            var path=membership;
            foreach(var pair in wanted.Where(p=>!images.ContainsKey(p.Key)).Take(12)) {
                if(path!=membership || IsDisposed) return;
                ImageReply reply;
                try {reply=await client.Call<ImageReply>(path,"account",pair.Value);}
                catch(SessionEnded){throw;}
                catch(IOException){continue;} // Fall back to the default icon if access or connectivity changed during refresh.
                if(path!=membership || IsDisposed) return;
                if(reply!=null && reply.hash!=null && pair.Key.EndsWith("/"+reply.hash,StringComparison.Ordinal) && reply.rgba!=null)
                    images[pair.Key]=FromRgba(reply.rgba);
            }
            rtfAvatars.Clear();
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
            foreach(var image in images.Values) image.Dispose();
            images.Clear(); rtfAvatars.Clear();
        }
        void ClearWorkspace() {
            DisposeWorkspaceImages(); sections=new ChannelSection[0]; availableChannels=new Channel[0]; directory.Clear();
            navSignature=null; adminButton.Visible=false; identityAvatar.Invalidate();
        }
        void RefreshWorkspaceColors() {
            rtfAvatars.Clear(); lastHistoryRtf=null; channels.Invalidate(); people.Invalidate(); identityAvatar.Invalidate();
            if(page!=null) RenderPage();
        }
        void DrawChannelIcon(Graphics g,Rectangle bounds,Channel c) {
            var img=SavedImage(false,c.channel_id,c.icon_hash);
            if(img!=null) {g.DrawImage(img,bounds);return;}
            TextRenderer.DrawText(g,c.kind=="voice" ? "\uE767" : "#",c.kind=="voice" ? voiceGlyph : Font,bounds,palette.Muted,
                TextFormatFlags.VerticalCenter|TextFormatFlags.HorizontalCenter|TextFormatFlags.NoPadding);
        }
        readonly Font voiceGlyph=new Font("Segoe MDL2 Assets",10);
        void DrawAvatar(Graphics g,Rectangle bounds,Member member) {
            if(member==null || palette==null || bounds.Width<1) return;
            var img=SavedImage(true,member.member_id,member.avatar_hash);
            if(img!=null) { g.DrawImage(img,bounds); return; }
            Color[] accents={Color.FromArgb(95,75,111),Color.FromArgb(66,98,93),Color.FromArgb(112,80,54),Color.FromArgb(70,89,120)};
            using(var b=new SolidBrush(accents[(int)(member.member_id & 3)]))
            using(var path=Rounded(bounds,Math.Min(12,bounds.Width))) g.FillPath(b,path);
            var name=member.display_name??"";
            string initial=name.Length==0 ? "?" : StringInfo.GetNextTextElement(name).ToUpperInvariant();
            TextRenderer.DrawText(g,initial,Font,bounds,Color.White,TextFormatFlags.VerticalCenter|TextFormatFlags.HorizontalCenter|TextFormatFlags.NoPadding|TextFormatFlags.NoPrefix);
        }
        void DrawPerson(object sender, DrawItemEventArgs e) {
            if(e.Index<0 || palette==null || e.Index>=people.Items.Count)return;
            var m=(Member)people.Items[e.Index]; var r=e.Bounds;
            e.Graphics.Clear(people.BackColor); DrawAvatar(e.Graphics,new Rectangle(2,r.Y+(r.Height-24)/2,24,24),m);
            TextRenderer.DrawText(e.Graphics,m.display_name,Font,new Rectangle(32,r.Y,Math.Max(1,r.Width-32),r.Height),
                palette.Text,TextFormatFlags.VerticalCenter|TextFormatFlags.EndEllipsis|TextFormatFlags.NoPrefix);
            e.DrawFocusRectangle();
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
            using(var bmp=new Bitmap(32,32,PixelFormat.Format24bppRgb))
            using(var g=Graphics.FromImage(bmp))
            using(var stream=new MemoryStream()) {
                g.Clear(palette.Canvas); DrawAvatar(g,new Rectangle(0,0,32,32),member);
                bmp.Save(stream,ImageFormat.Bmp);
                // RTF expects a DIB without the 14-byte BMP file header.
                var data=stream.ToArray();
                pic=@"{\pict\dibitmap0\picw32\pich32\picwgoal330\pichgoal330 "+
                    BitConverter.ToString(data,14).Replace("-","")+"} ";
                rtfAvatars[key]=pic; return pic;
            }
        }
        void RenderWorkspaceHistory() {
            var rtf=new StringBuilder(@"{\rtf1\ansi\uc1{\fonttbl{\f0 Segoe UI;}}{\colortbl;");
            rtf.Append(RtfColor(palette.Text)).Append(RtfColor(palette.Muted)).Append(@"}\f0 ");
            int count=0;
            foreach(var m in page.messages) {
                if(m.expires_at_ms<=page.server_time_ms+checkedPage.ElapsedMilliseconds)continue;
                if(count++>0)rtf.Append(@"\par ");
                Member author=null;if(m.author_id.HasValue)directory.TryGetValue(m.author_id.Value,out author);
                rtf.Append(@"\pard\sa36\cf1\fs20 ").Append(RtfAvatar(author)).Append(@"\b ")
                    .Append(RtfText(author==null ? "Former member" : author.display_name)).Append(@"\b0  \cf2\fs17 ")
                    .Append(RtfText(DateTimeOffset.FromUnixTimeMilliseconds(m.created_at_ms).LocalDateTime.ToString("g")))
                    .Append(@"\par\pard\sa100\cf1\fs21 ").Append(RtfText(m.body));
                foreach(var file in m.attachments) rtf.Append(@"\line\cf2 ").Append(RtfText(file.filename));
            }
            if(count==0)rtf.Append(@"\cf2 No messages on this page.");
            string value=rtf.Append('}').ToString();
            if(value==lastHistoryRtf)return;
            feed.Rtf=value;lastHistoryRtf=value;
            feed.SelectionStart=before==long.MaxValue ? feed.TextLength : 0;feed.ScrollToCaret();
        }
        sealed class SettingsView : Form
        {
            readonly ChatForm app;
            readonly TableLayoutPanel rail=Stack(), page=Stack();
            readonly Panel scroll=new Panel { Dock=DockStyle.Fill, AutoScroll=true, Padding=new Padding(20,12,22,18) };
            readonly Label feedback=LabelFor("");
            readonly Dictionary<string,Button> links=new Dictionary<string,Button>();
            string active;
            long selectedRole;
            int accessRequest;
            bool saving;

            public SettingsView(ChatForm app,string first)
            {
                this.app=app; Font=app.Font; Text="Settings · Noise"; Icon=app.Icon;
                MinimizeBox=false; MaximizeBox=false; ShowInTaskbar=false; StartPosition=FormStartPosition.CenterParent;
                MinimumSize=new Size(530,430); ClientSize=new Size(710,540); AutoScaleMode=AutoScaleMode.Font;
                var layout=Grid(2,2);
                layout.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute,152)); layout.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,100));
                layout.RowStyles.Add(new RowStyle(SizeType.Percent,100)); layout.RowStyles.Add(new RowStyle(SizeType.AutoSize));
                var side=new Panel {Dock=DockStyle.Fill, Tag="rail",Padding=new Padding(12,12,10,12)};
                side.Controls.Add(rail); layout.Controls.Add(side,0,0); layout.SetRowSpan(side,2);
                Append(rail,app.WorkspaceLabel("Settings",true));
                AddLink("Profile"); AddLink("Themes");
                if(app.IsOwner) {
                    Append(rail,app.WorkspaceLabel("Server",false));
                    AddLink("Channels"); AddLink("Sections"); AddLink("Access");
                }
                scroll.Controls.Add(page); layout.Controls.Add(scroll,1,0);
                var footer=Grid(2,1); footer.Dock=DockStyle.Fill; footer.AutoSize=true; footer.Padding=new Padding(14,4,14,8);
                footer.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,100)); footer.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
                feedback.AutoSize=false;feedback.Dock=DockStyle.Fill;feedback.TextAlign=ContentAlignment.MiddleLeft;feedback.AccessibleName="Settings status";
                var done=ButtonFor("Done"); done.Click+=(s,e)=>Close(); CancelButton=done;
                footer.Controls.Add(feedback,0,0);footer.Controls.Add(done,1,0);layout.Controls.Add(footer,1,1);
                Controls.Add(layout); FormClosing+=(s,e)=>{if(saving)e.Cancel=true;};
                ShowPage(links.ContainsKey(first) ? first : "Profile");
            }
            void AddLink(string name)
            {
                var b=ButtonFor(name); b.AutoSize=false; b.Height=32; b.Dock=DockStyle.Top;
                b.TextAlign=ContentAlignment.MiddleLeft;b.Click+=(s,e)=>ShowPage(name); links[name]=b; Append(rail,b);
            }
            void ShowPage(string name)
            {
                accessRequest++; active=name; feedback.Text=""; scroll.AutoScrollPosition=Point.Empty;
                page.SuspendLayout();
                foreach(Control c in page.Controls.Cast<Control>().ToArray())c.Dispose();
                page.RowStyles.Clear();page.RowCount=0;
                foreach(var link in links)link.Value.Tag=link.Key==name ? "card":"switch";
                Append(page,app.WorkspaceLabel(name,true));
                if(name=="Profile")Profile();
                if(name=="Themes")Themes();
                if(name=="Channels")Channels();
                if(name=="Sections")Sections();
                if(name=="Access")LoadAccess();
                page.ResumeLayout(true); app.PaintControls(this,app.palette.Canvas);
            }
            void Field(string name,Control c) {
                Append(page,app.WorkspaceLabel(name,false)); c.AccessibleName=name; c.Dock=DockStyle.Top; Append(page,c);
            }
            Button ActionButton(string name,bool primary) {
                var b=ButtonFor(name); b.Margin=new Padding(0,8,4,5);if(primary)b.Tag="primary";Append(page,b);return b;
            }
            void Save(Button b,Func<Task> write,string message) {
                b.Click+=async(s,e)=>{
                    if(saving)return; saving=true; page.Enabled=rail.Enabled=false; feedback.Text="Saving…";
                    try {
                        await write();
                        await app.RefreshHost();
                        ShowPage(active);feedback.Text=message;
                    }
                    catch(SessionEnded ex){saving=false;Close();app.CloseMember();app.status.Text=ex.Message;}
                    catch(Exception ex){feedback.Text=ex.Message;}
                    finally{saving=false;if(!IsDisposed){page.Enabled=rail.Enabled=true;}}
                };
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
                Field("Server nickname",nickname);
                var picture=new ImagePicker(app,true);
                picture.Set(app.currentMember,null);Field("Avatar",picture);
                Save(ActionButton("Save profile",true),async()=>{
                    var patch=new Dictionary<string,object>{{"op","set_profile"}};
                    string name=NameOf(nickname);
                    if(name!=app.currentMember.display_name)patch["display_name"]=name;
                    if(picture.Payload!=null)patch["avatar_rgba"]=picture.Payload;
                    if(patch.Count>1)await app.client.Call<object>(app.membership,"account",patch);
                },"Profile saved.");
            }
            void Themes()
            {
                var choices=Choice("Theme"); choices.Items.AddRange(builtIns);
                choices.Items.AddRange(app.appearance.Themes.Select(t=>t.Name).ToArray());choices.SelectedItem=app.appearance.Selected;
                Field("Color theme",choices);
                choices.SelectedIndexChanged+=(s,e)=>{app.ApplyTheme((string)choices.SelectedItem,true);ShowPage("Themes");};
                var create=ActionButton("Create custom theme",false);
                create.Click+=(s,e)=>{app.EditTheme(null,this);ShowPage("Themes");};
                var custom=app.appearance.Themes.FirstOrDefault(t=>t.Name==app.appearance.Selected);
                if(custom!=null)ActionButton("Edit selected theme",false).Click+=(s,e)=>{app.EditTheme(custom,this);ShowPage("Themes");};
            }
            async void LoadAccess()
            {
                int request=accessRequest;
                try {
                    var found=await app.client.Call<RolesReply>(app.membership,"account",new {op="list_roles"});
                    if(IsDisposed || request!=accessRequest)return;
                    var name=new TextBox {MaxLength=32}; Field("New role name",name);
                    Save(ActionButton("Create role",true),async()=>{
                        var role=await app.client.Call<ServerRole>(app.membership,"account",new {op="create_role",name=NameOf(name)});
                        selectedRole=role.role_id;
                    },"Role created.");
                    if(found.roles.Length>0)BuildRoleEditor(found.roles);
                    app.PaintControls(this,app.palette.Canvas);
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
                    var existing=new ListBox {IntegralHeight=false,Height=Math.Min(130,app.sections.Length*23+10)};
                    existing.Items.AddRange(app.sections);Field("Server sections",existing);
                }
                var name=new TextBox {MaxLength=64}; Field("New section name",name);
                Save(ActionButton("Create section",true),()=>app.client.Call<object>(app.membership,"account",
                    new {op="create_section",name=NameOf(name)}),"Section created.");
            }
            void Channels()
            {
                var name=new TextBox {MaxLength=64};Field("New channel name",name);
                var kind=Choice("Channel type");kind.Items.AddRange(new[]{"Text","Voice"});kind.SelectedIndex=0;Field("Channel type",kind);
                var section=SectionChoice(null);Field("Section",section);
                var restricted=new CheckBox {Text="Private channel",AutoSize=true};Append(page,restricted);
                var art=new ImagePicker(app,false); art.Set(null,new Channel {kind="text"});Field("New channel icon",art);
                kind.SelectedIndexChanged+=(s,e)=>art.SetKind(kind.SelectedIndex==0?"text":"voice");
                Save(ActionButton("Create channel",true),()=>{
                    var command=new Dictionary<string,object>{{"op","create_channel"},{"name",NameOf(name)},
                        {"kind",kind.SelectedIndex==0 ? "text":"voice"},{"private",restricted.Checked},{"section_id",SectionId(section)}};
                    if(!String.IsNullOrEmpty(art.Payload))command["icon_rgba"]=art.Payload;
                    return app.client.Call<object>(app.membership,"account",command);
                },"Channel created.");
                if(app.availableChannels.Length==0)return;
                Append(page,app.WorkspaceLabel("Edit channel",true));
                var channels=Choice("Channel to edit");channels.Items.AddRange(app.availableChannels);channels.SelectedIndex=0;
                Field("Channel to edit",channels);
                Channel first=(Channel)channels.SelectedItem; var move=SectionChoice(first.section_id);Field("Move to section",move);
                var selectedIcon=new ImagePicker(app,false);selectedIcon.Set(null,first);Field("Channel icon",selectedIcon);
                channels.SelectedIndexChanged+=(s,e)=>{
                    var c=(Channel)channels.SelectedItem;
                    move.SelectedItem=app.sections.FirstOrDefault(x=>x.section_id==c.section_id);
                    if(move.SelectedIndex<0)move.SelectedIndex=0;
                    selectedIcon.Set(null,c);
                };
                Save(ActionButton("Save channel section",false),()=>app.client.Call<object>(app.membership,"account",
                    new {op="set_channel_section",channel_id=((Channel)channels.SelectedItem).channel_id,section_id=SectionId(move)}),"Channel section saved.");
                Save(ActionButton("Save channel icon",false),()=>{
                    if(selectedIcon.Payload==null)throw new ArgumentException("Choose an image or use the default icon.");
                    return app.client.Call<object>(app.membership,"account",new {op="set_channel_icon",channel_id=((Channel)channels.SelectedItem).channel_id,rgba=selectedIcon.Payload});
                },"Channel icon saved.");
            }
        }
        sealed class ImagePicker : FlowLayoutPanel
        {
            readonly ChatForm app;
            readonly bool avatar;
            readonly PictureBox preview=new PictureBox {Size=new Size(38,38),Margin=new Padding(0,0,9,0)};
            readonly Label error=LabelFor("");
            Bitmap replacement;
            Member member;Channel channel;
            public string Payload {get;private set;}
            public ImagePicker(ChatForm app,bool avatar) {
                this.app=app;this.avatar=avatar;AutoSize=true; Dock=DockStyle.Top;
                var pick=ButtonFor("Choose image…");var clear=ButtonFor("Use default");
                preview.AccessibleName=avatar?"Avatar preview":"Channel icon preview"; preview.Paint+=Draw;
                pick.Click+=(s,e)=>ChooseFile();clear.Click+=(s,e)=>Change("",null);
                Controls.Add(preview);Controls.Add(pick);Controls.Add(clear);SetFlowBreak(clear,true);
                error.Visible=false;error.AutoSize=true;Controls.Add(error);
            }
            public void Set(Member m,Channel c) {member=m;channel=c;Change(null,null);}
            public void SetKind(string kind) {if(channel!=null){channel.kind=kind;preview.Invalidate();}}
            void Change(string value,Bitmap image) {
                if(replacement!=null)replacement.Dispose();replacement=image;
                Payload=value;error.Visible=false;preview.Invalidate();
            }
            protected override void Dispose(bool disposing) {
                if(disposing && replacement!=null){replacement.Dispose();replacement=null;}
                base.Dispose(disposing);
            }
            void Draw(object sender,PaintEventArgs e) {
                var bounds=preview.ClientRectangle;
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
            if(membership==null || settingsOpen || busy)return;
            settingsOpen=true;
            try {using(var dialog=new SettingsView(this,pageName))dialog.ShowDialog(this);}
            finally{settingsOpen=false;}
        }
    }
}
