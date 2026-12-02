using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Text;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows.Forms;

namespace Noise.Desktop
{
    // Built only for the disposable host check. It pumps WinForms events without showing a window.
    internal sealed partial class ChatForm
    {
        static void Check(bool success, string step)
        {
            if (!success) throw new Exception("Desktop check failed at " + step);
        }

        internal async Task Exercise(string link)
        {
            Check(wordmark.Image.Width > 80 && Icon != null, "embedded branding");
            Check(AcceptButton == entryActions[EntryMode.Invite] && invite.UseSystemPasswordChar, "fresh welcome screen");
            ShowEntry(EntryMode.Saved,false);
            Check(AcceptButton == entryActions[EntryMode.Saved], "saved membership action");
            await Act(() => OpenMember(""));
            Check(entryStatus.Text == "Select an existing membership file.", "welcome form reports invalid path");
            ShowEntry(EntryMode.Account,false);
            Check(AcceptButton == entryActions[EntryMode.Account] && password.UseSystemPasswordChar && status.Text == "", "account action and reset");
            ShowEntry(EntryMode.Invite,false);
            ApplyTheme("Nord", true);
            Check(welcomeMark.Image == wordmark.Image && entryActions[EntryMode.Invite].BackColor == palette.Accent, "themed welcome brand and primary action");
            Check(feed.BackColor.ToArgb() == ColorTranslator.FromHtml("#2e3440").ToArgb(), "Nord conversation palette");
            appearance.Themes.Add(new CustomTheme { Name = "Fixture", Canvas = "#112233", Accent = "#ffcc66" });
            ApplyTheme("Fixture", true);
            var saved = new JavaScriptSerializer().Deserialize<AppearanceSettings>(File.ReadAllText(SettingsPath));
            Check(saved.Selected == "Fixture" && saved.Themes.Single().Canvas == "#112233", "saved custom appearance");
            ApplyTheme("Dark", true); ApplyTheme("Light", true);
            invite.Text = link;
            display.Text = "Test \"pilot\"";
            await Act(JoinHost);
            Check(selected != null && identity.Text == display.Text && invite.Text.Length == 0, "join");
            string owner = membership;
            await CheckHostedServer(owner);
            using (var returning = new ChatForm(playerPath, profiles)) {
                Check(returning.AcceptButton == returning.entryActions[EntryMode.Saved] &&
                    returning.memberFile.Text == owner && returning.membership == null, "returning welcome awaits Connect");
            }
            string friendLink = await client.CreateInvite(owner, DateTimeOffset.UtcNow.AddHours(1), 1);
            Check(friendLink.Split('#')[0] == link.Split('#')[0], "invite carries the reachable native transport");
            string friend = await client.Join(friendLink, "Synthetic friend");
            await CheckFiles(owner, friend);
            var guest = await client.Call<Member>(friend, "account", new { op = "whoami" });
            Check(guest.display_name == "Synthetic friend", "redeeming the desktop invite");
            var separate = new NativeClient(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "noise-probe.exe"),
                Path.Combine(profiles, "another-device"));
            bool refused = false;
            try { await separate.Join(friendLink, "Second friend"); }
            catch (IOException) { refused = true; }
            Check(refused, "native invite use limit");
            await CheckWorkspaceSettings(owner,friend);
            await CheckRoomAndWatch(owner,friend);
            string message = "Synthetic \u00e9 / \u30ce\u30a4\u30ba " + Guid.NewGuid().ToString("N");
            compose.Text = message;
            await Act(SendMessage);
            Check(compose.Text.Length == 0 && feed.Text.Contains(message), "posting Unicode");
            string retryMessage = "Delivery retry " + Guid.NewGuid().ToString("N");
            compose.Text = retryMessage;
            SaveDraft();
            // Simulate a response lost after the host committed the request.
            await client.Send(owner, selected.channel_id, drafts[selected.channel_id].Id, retryMessage);
            await Act(SendMessage);
            Check(page.messages.Count(m => m.body == retryMessage) == 1, "idempotent retry");
            await client.Call<object>(owner, "account", new { op = "create_channel", name = "other", kind = "text", @private = false });
            await Act(RefreshHost);
            compose.Text = "Unsent local draft";
            Channel first = selected;
            var other = availableChannels.Single(c => c.name == "other");
            SelectChannel(other);
            await Act(LoadPage);
            Check(!feed.Text.Contains(message) && compose.Text == "", "changing channels");
            SelectChannel(first);
            await Act(LoadPage);
            Check(feed.Text.Contains(message) && compose.Text == "Unsent local draft", "restoring a channel draft");
            CloseMember();
            await Act(() => OpenMember(owner));
            Check(feed.Text.Contains(message), "reopening the membership and history");

            var pw = Guid.NewGuid().ToString("N");
            await client.Call<object>(owner, "account", new { op = "upgrade", username = "desktopcheck", password = pw });
            CloseMember(); knownFile.Text = owner; username.Text = "desktopcheck"; password.Text = pw;
            await Act(SignInAccount);
            Check(membership != null && membership != owner && password.Text.Length == 0 && feed.Text.Contains(message), "account sign-in");
            var fresh = membership;
            await client.Call<object>(fresh, "account", new { op = "sign_out" });
            await Act(RefreshHost);
            Check(feed.Text.Length == 0 && membership == null, "clearing revoked history");
            CloseMember();

            var json = new JavaScriptSerializer();
            var wrong = json.Deserialize<Dictionary<string, object>>(File.ReadAllText(owner));
            wrong["pin"] = new string('0', 64);
            var wrongPath = Path.Combine(profiles, "wrong-pin.json");
            File.WriteAllText(wrongPath, json.Serialize(wrong), new UTF8Encoding(false));
            await Act(() => OpenMember(wrongPath));
            Check(membership == null && selected == null && feed.Text.Length == 0, "rejecting an incorrect pin");
        }

        static IEnumerable<Control> Descendants(Control root)
        {
            foreach(Control c in root.Controls) {
                yield return c;
                foreach(var child in Descendants(c))yield return child;
            }
        }
        static T Setting<T>(Control dialog,string label) where T:Control {
            return Descendants(dialog).OfType<T>().Single(c=>c.AccessibleName==label);
        }
        static async Task SubmitSetting(Form dialog,string button,string expected)
        {
            var control=Descendants(dialog).OfType<Button>().Single(c=>c.Text==button);
            var click=typeof(Button).GetMethod("OnClick",System.Reflection.BindingFlags.NonPublic|System.Reflection.BindingFlags.Instance);
            click.Invoke(control,new[]{EventArgs.Empty});
            await WaitForSettingStatus(dialog,expected);
        }
        static async Task WaitForSettingStatus(Form dialog,string expected) {
            var status=Setting<Label>(dialog,"Settings status");
            for(int i=0;i<200 && status.Text=="Saving\u2026";i++) await Task.Delay(50);
            Check(status.Text==expected,"expected settings status "+expected+" ("+status.Text+")");
        }
        [System.Runtime.InteropServices.DllImport("user32.dll")]
        static extern bool PrintWindow(IntPtr hwnd,IntPtr hdc,uint flags);

        async Task LayoutSnapshot(string friend)
        {
            string target=Environment.GetEnvironmentVariable("NOISE_DESKTOP_CHECK_SCREENSHOT");
            if(String.IsNullOrEmpty(target))return;
            string probe=Path.Combine(AppDomain.CurrentDomain.BaseDirectory,"noise-probe.exe");
            var room=availableChannels.First(c=>c.kind=="voice" && c.accessible);
            await client.Call<object>(friend,"account",new {op="online_members",client_id="desktop-preview",voice_channel=room.channel_id});
            using(var preview=new ChatForm(probe,Path.Combine(profiles,"layout-check"),playerPath)) {
                preview.StartPosition=FormStartPosition.Manual; preview.Location=new Point(-16000,-16000);preview.ShowInTaskbar=false;
                preview.Size=Dpi.Sz(1190,720); preview.Show();
                await preview.Act(()=>preview.OpenMember(membership));
                preview.timer.Stop();preview.LayoutPanes(false);preview.PerformLayout();preview.Update();
                Check(!preview.busy && preview.settingsButton.Enabled && preview.serverRail.Enabled && preview.addServerButton.Visible,
                    "account settings and server rail available");
                Action<string> capture=destination=>{using(var bitmap=new Bitmap(preview.Width,preview.Height)) {
                    using(var g=Graphics.FromImage(bitmap)) {
                        IntPtr dc=g.GetHdc(); bool printed;
                        try {printed=PrintWindow(preview.Handle,dc,2);}finally{g.ReleaseHdc(dc);}
                        if(!printed)preview.DrawToBitmap(bitmap,new Rectangle(0,0,preview.Width,preview.Height));
                    }
                    bitmap.Save(destination,System.Drawing.Imaging.ImageFormat.Png);
                }};
                Check(preview.settingsButton.AccessibleName=="Settings" && preview.settingsButton.Text!="Settings" &&
                    preview.currentServerLabel.Text.Length>0 && preview.onlineTree.Visible &&
                    preview.onlineTree.PointToScreen(Point.Empty).X>preview.conversation.PointToScreen(Point.Empty).X,
                    "gear, active host and right-hand roster");
                await preview.Act(()=>preview.JoinVoiceChannel(preview.availableChannels.First(c=>c.kind=="voice" && c.accessible)));
                preview.Update();
                Check(preview.voiceView.Visible && preview.onlineTree.Visible && preview.tiles.Controls.Count>0,"visible room tiles and role roster");
                capture(Path.Combine(Path.GetDirectoryName(Path.GetFullPath(target)),Path.GetFileNameWithoutExtension(target)+"-voice.png"));
                preview.channels.SelectedNode=preview.channels.Nodes.Find("channel-"+preview.selected.channel_id,true).Single();
                for(int i=0;i<200 && preview.busy;i++)await Task.Delay(25);
                preview.Update();
                Check(preview.conversation.Visible && preview.voiceDock.Visible && preview.onlineTree.Visible,"chat, joined-room dock and roster share the workspace");
                capture(target);
                preview.Close();
            }
            await client.Call<object>(friend,"account",new {op="leave_workspace",client_id="desktop-preview"});
        }
        static async Task<T> WaitSetting<T>(Control dialog,string label) where T:Control
        {
            for(int i=0;i<200;i++){
                var field=Descendants(dialog).OfType<T>().FirstOrDefault(c=>c.AccessibleName==label);
                if(field!=null)return field;
                await Task.Delay(50);
            }
            throw new Exception("Desktop check failed at loading "+label);
        }
        async Task CheckPrivateAccess(string owner,string friend)
        {
            var guest=await client.Call<Member>(friend,"account",new {op="whoami"});
            await client.Call<object>(owner,"account",new {op="create_channel",name="Club",kind="text",@private=true});
            await RefreshHost();
            var restricted=availableChannels.Single(c=>c.name=="Club");
            using(var dialog=new SettingsView(this,"Access")) {
                (await WaitSetting<TextBox>(dialog,"New role name")).Text="Club members";
                await SubmitSetting(dialog,"Create role","Role created.");
                var select=await WaitSetting<ComboBox>(dialog,"Private channel");
                select.SelectedItem=restricted;
                await SubmitSetting(dialog,"Grant channel access","Channel access updated.");
                var member=await WaitSetting<ComboBox>(dialog,"Member");
                member.SelectedItem=directory[guest.member_id];
                await SubmitSetting(dialog,"Add member to role","Role membership updated.");
                await client.Call<object>(friend,"account",new {op="online_members",client_id="desktop-role-check"});
                await RefreshOnlineMembers();
                Check(onlineTree.Nodes.Cast<TreeNode>().Single(n=>n.Text.StartsWith("Club members  ·")).Nodes.Cast<TreeNode>().Any(n=>((Member)n.Tag).member_id==guest.member_id),
                    "chat-only member appears under the assigned role");
                var visible=await client.Call<ChannelReply>(friend,"account",new {op="list_channels"});
                Check(visible.channels.Any(c=>c.channel_id==restricted.channel_id && c.accessible),"private grant works from another membership");
                member=await WaitSetting<ComboBox>(dialog,"Member");member.SelectedItem=directory[guest.member_id];
                await SubmitSetting(dialog,"Remove member from role","Role membership updated.");
                Check(onlineTree.Nodes["rank-member"].Nodes.Cast<TreeNode>().Any(n=>((Member)n.Tag).member_id==guest.member_id),
                    "online roster reflects role removal");
                await client.Call<object>(friend,"account",new {op="leave_workspace",client_id="desktop-role-check"});
                await RefreshOnlineMembers();
                Check(!onlineMembers.Any(m=>m.member_id==guest.member_id),"departed chat-only member leaves the roster");
                visible=await client.Call<ChannelReply>(friend,"account",new {op="list_channels"});
                Check(!visible.channels.Any(c=>c.channel_id==restricted.channel_id),"private access is removed");
            }
            await client.Call<object>(owner,"account",new {op="create_channel",name="Club voice",kind="voice",@private=true});
            await RefreshHost();
            var clubRoom=availableChannels.Single(c=>c.name=="Club voice");
            var roles=await client.Call<RolesReply>(owner,"account",new {op="list_roles"});
            long roleId=roles.roles.Single(r=>r.name=="Club members").role_id;
            await client.Call<object>(owner,"account",new {op="grant_channel",role_id=roleId,channel_id=clubRoom.channel_id});
            await client.Call<object>(owner,"account",new {op="assign_role",role_id=roleId,member_id=guest.member_id});
            using(var listener=new ChatForm(Path.Combine(AppDomain.CurrentDomain.BaseDirectory,"noise-probe.exe"),profiles,playerPath)){
                await listener.Act(()=>listener.OpenMember(friend));
                await listener.Act(()=>listener.JoinVoiceChannel(clubRoom));
                Check(listener.voiceConnected && listener.viewingVoice && listener.output!=null,"granted listener joins private room");
                await listener.Act(()=>listener.OpenTextChannel(listener.selected));
                await client.Call<object>(owner,"account",new {op="revoke_channel",role_id=roleId,channel_id=clubRoom.channel_id});
                await listener.Act(listener.RefreshHost);
                Check(listener.mediaRoom==null && !listener.voiceConnected && listener.output==null && listener.tiles.Controls.Count==0 &&
                      !listener.availableChannels.Any(c=>c.channel_id==clubRoom.channel_id) && listener.onlineMembers.Any(m=>m.member_id==guest.member_id),
                      "access revoked while reading chat clears room and media while retaining workspace presence");
            }
        }
        async Task CheckWorkspaceSettings(string owner,string friend)
        {
            using(var themes=new SettingsView(this,"Themes")) {
                themes.StartPosition=FormStartPosition.Manual;
                themes.Location=new Point(-16000,-16000);themes.ShowInTaskbar=false;themes.Show(this);
                var before=appearance.Selected;
                var previous=Setting<RadioButton>(themes,before);
                var nord=Setting<RadioButton>(themes,"Nord");
                Check(previous.Checked && !nord.Checked,"theme library marks current theme");
                nord.PerformClick();
                Check(appearance.Selected=="Nord" && nord.Checked && !previous.Checked,"theme card applies immediately");
                Check(new JavaScriptSerializer().Deserialize<AppearanceSettings>(File.ReadAllText(SettingsPath)).Selected=="Nord","theme card persists");
                ApplyTheme(before,true);
            }
            string png=Path.Combine(profiles,"synthetic-avatar.png");
            using(var image=new Bitmap(64,48)) {
                using(var g=Graphics.FromImage(image)) {g.Clear(Color.DarkCyan);g.FillRectangle(Brushes.Gold,20,10,26,26);}
                image.Save(png,System.Drawing.Imaging.ImageFormat.Png);
            }
            string original=currentMember.display_name;
            using(var dialog=new SettingsView(this,"Profile")) {
                Setting<TextBox>(dialog,"Server nickname").Text="Synthetic captain";
                Setting<TextBox>(dialog,"About me").Text="Testing 4K audio and profiles";
                Setting<ImagePicker>(dialog,"Avatar").LoadImage(png);
                await SubmitSetting(dialog,"Save profile","Profile saved.");
            }
            var who=await client.Call<Member>(owner,"account",new {op="whoami"});
            var visible=await client.Call<ImageReply>(friend,"account",new {op="get_member_avatar",member_id=ownMemberId});
            Check(who.display_name=="Synthetic captain" && who.bio=="Testing 4K audio and profiles" && who.avatar_hash==visible.hash && Convert.FromBase64String(visible.rgba).Length==4096 &&
                  SavedImage(true,ownMemberId,who.avatar_hash)!=null && identity.Text==who.display_name,"nickname, bio and avatar read across memberships");
            using(var dialog=new SettingsView(this,"Sections")) {
                Setting<TextBox>(dialog,"New section name").Text="Hangout";
                await SubmitSetting(dialog,"Create section","Section created.");
            }
            long section=sections.Single(c=>c.name=="Hangout").section_id;
            using(var dialog=new SettingsView(this,"Channels")) {
                Setting<TextBox>(dialog,"Channel name").Text="clips";
                Setting<ComboBox>(dialog,"Section").SelectedItem=sections.Single(c=>c.section_id==section);
                Setting<ImagePicker>(dialog,"New channel icon").LoadImage(png);
                await SubmitSetting(dialog,"Create channel","Channel created.");
            }
            var clips=availableChannels.Single(c=>c.name=="clips");
            var branch=channels.Nodes.Cast<TreeNode>().Single(n=>n.Text=="Hangout");
            Check(branch.Nodes.Cast<TreeNode>().Any(n=>n.Text=="clips") && clips.section_id==section && clips.icon_hash!=null,"grouped channel and icon");
            var icon=await client.Call<ImageReply>(friend,"account",new {op="get_channel_icon",channel_id=clips.channel_id});
            Check(icon.hash==clips.icon_hash && icon.rgba==visible.rgba,"shared channel icon bytes");
            await LayoutSnapshot(friend);
            using(var dialog=new SettingsView(this,"Channels")) {
                dialog.StartPosition=FormStartPosition.Manual;dialog.Location=new Point(-16000,-16000);dialog.ShowInTaskbar=false;dialog.Show(this);
                Setting<ComboBox>(dialog,"Channel to edit").SelectedItem=clips;
                var destination=Setting<ComboBox>(dialog,"Move to section");
                destination.Focus();destination.DroppedDown=true;
                SendMessage(destination.Handle,0x100,new IntPtr((int)Keys.Home),IntPtr.Zero);
                SendMessage(destination.Handle,0x100,new IntPtr((int)Keys.Escape),IntPtr.Zero);
                Check(destination.SelectedIndex!=0 && clips.section_id==section,"Escape cancels browsing channel sections");
                destination.DroppedDown=true;
                SendMessage(destination.Handle,0x100,new IntPtr((int)Keys.Home),IntPtr.Zero);
                SendMessage(destination.Handle,0x100,new IntPtr((int)Keys.Enter),IntPtr.Zero);
                await WaitForSettingStatus(dialog,"Channel moved.");
            }
            using(var dialog=new SettingsView(this,"Channels")) {
                Setting<ComboBox>(dialog,"Channel to edit").SelectedItem=availableChannels.Single(c=>c.channel_id==clips.channel_id);
                var art=Setting<ImagePicker>(dialog,"Channel icon");
                var reset=Descendants(art).OfType<Button>().Single(c=>c.Text=="Use default");
                typeof(Button).GetMethod("OnClick",System.Reflection.BindingFlags.NonPublic|System.Reflection.BindingFlags.Instance).Invoke(reset,new[]{EventArgs.Empty});
                await WaitForSettingStatus(dialog,"Channel icon updated.");
            }
            Check(availableChannels.Any(c=>c.channel_id==clips.channel_id && c.section_id==null && c.icon_hash==null),"ungroup channel and restore default icon");
            using(var dialog=new SettingsView(this,"Profile")) {
                Setting<TextBox>(dialog,"Server nickname").Text=original;
                var reset=Descendants(dialog).OfType<Button>().Single(c=>c.Text=="Use default");
                typeof(Button).GetMethod("OnClick",System.Reflection.BindingFlags.NonPublic|System.Reflection.BindingFlags.Instance).Invoke(reset,new[]{EventArgs.Empty});
                await SubmitSetting(dialog,"Save profile","Profile saved.");
            }
            Check(currentMember.avatar_hash==null && identity.Text==original,"default profile restored");
            await CheckPrivateAccess(owner,friend);
            using(var guest=new ChatForm(Path.Combine(AppDomain.CurrentDomain.BaseDirectory,"noise-probe.exe"),profiles)) {
                await guest.OpenMember(friend);
                using(var prefs=new SettingsView(guest,"Channels"))
                    Check(!Descendants(prefs).OfType<Button>().Any(b=>b.Text=="Channels" || b.Text=="Sections" || b.Text=="Access" || b.Text=="Invites"),"guest settings are role scoped");
                await client.Call<object>(owner,"account",new {op="set_moderator", member_id=guest.ownMemberId, moderator=true});
                await guest.RefreshHost();
                using(var prefs=new SettingsView(guest,"Connection")) {
                    var buttons=Descendants(prefs).OfType<Button>().Select(b=>b.Text).ToArray();
                    Check(buttons.Contains("Invites") && buttons.Contains("Disconnect from server") &&
                        !buttons.Any(b=>b=="Channels" || b=="Sections" || b=="Access"),"moderator settings and saved server connection");
                }
                await client.Call<object>(owner,"account",new {op="set_moderator", member_id=guest.ownMemberId, moderator=false});
                await guest.RefreshHost();
                using(var prefs=new SettingsView(guest,"Profile"))
                    Check(!Descendants(prefs).OfType<Button>().Any(b=>b.Text=="Invites"),"moderator privileges update after demotion");
            }
        }

        async Task CheckRoomAndWatch(string owner,string friend)
        {
            await client.Call<object>(owner, "account", new { op = "create_channel", name = "closed", kind = "voice", @private = true });
            await Act(RefreshHost);
            var room = availableChannels.First(c=>c.kind=="voice" && c.accessible);
            Check(mediaRoom==null && !availableChannels.Any(c=>c.accessible && c.name=="closed") &&
                onlineMembers.Any(m=>m.member_id==ownMemberId),"authorized chat-only roster");
            await ActivateVoiceNode(channels.Nodes.Find("channel-"+room.channel_id,true).Single());
            Check(voiceConnected && viewingVoice && tiles.Controls.Count==1 && tiles.Controls[0].AccessibleName==currentMember.display_name,
                "entering a silent room shows the listener's avatar");
            await client.Call<object>(friend,"account",new {op="online_members",client_id="desktop-watching",voice_channel=room.channel_id});
            var path = Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "examples", "desktop-presence-fixture.exe");
            var start = new ProcessStartInfo(path, NativeClient.Quote(owner) + " " + room.channel_id) {
                UseShellExecute = false, CreateNoWindow = true, RedirectStandardInput = true, RedirectStandardOutput = true, RedirectStandardError = true
            };
            using (var fixture = Process.Start(start))
            {
                fixture.BeginErrorReadLine();
                try {
                    var ready = fixture.StandardOutput.ReadLineAsync();
                    Check(await Task.WhenAny(ready, Task.Delay(15000)) == ready && ready.Result == "ready", "synthetic publications");
                    await Act(RefreshHost);
                    Check(roomCount.Text.StartsWith("2 in room",StringComparison.Ordinal) && tiles.Controls.Cast<Control>().Count(c=>c.Tag is Member)==2 &&
                          tiles.Controls.Cast<Control>().Count(c=>c.Tag is Track && c.Controls.OfType<Button>().Any(b=>b.Text=="Watch"))==3 &&
                          VoiceParticipants().Any(m=>m.display_name==display.Text) && streams.Items.Count == 3,
                          "participant tiles stay present while streams are offered");
                    var firstOffer=tiles.Controls.Cast<Control>().First(c=>c.Tag is Track);
                    var offered=(Track)firstOffer.Tag;
                    typeof(Button).GetMethod("OnClick",System.Reflection.BindingFlags.NonPublic|System.Reflection.BindingFlags.Instance)
                        .Invoke(firstOffer.Controls.OfType<Button>().Single(),new[]{EventArgs.Empty});
                    for(int i=0;i<200 && busy;i++)await Task.Delay(25);
                    Check(player!=null && watchedSources.Length==1 && offered.Matches(watchedSources[0]),
                        "watching from the grid opens the advertised publication");
                    var singleViewer=player;
                    var embeddedHandle=playbackStage.Handle;
                    SetStreamFocus(false);
                    Check(player==singleViewer && playbackStage.Handle==embeddedHandle && playbackStage.Parent.Tag is Track &&
                          ((Track)playbackStage.Parent.Tag).Matches(offered), "grid previews the same live publication");
                    SetStreamFocus(true);
                    Check(playbackStage.Parent==streamHero && playbackStage.Handle==embeddedHandle,
                          "stream focus restores the same decoder window");
                    Check(playbackStage.Dock == DockStyle.Fill && streamHeroBar.Dock == DockStyle.None &&
                          streamHero.Controls.GetChildIndex(streamHeroBar) < streamHero.Controls.GetChildIndex(playbackStage),
                          "stream controls overlay the decoder surface");
                    ToggleTheater();
                    Check(theaterMode && player==singleViewer, "theater keeps the running stream");
                    ToggleTheater();
                    StopPlayer();
                    File.Delete(Path.Combine(profiles,"player-check.txt"));
                    await CheckMediaControls();
                    await Act(()=>JoinVoiceChannel(room));
                    await Act(RefreshHost);
                    var published = streams.Items.Cast<Track>().OrderBy(t => t.track).ToArray();
                    foreach (var t in published) streams.SetItemChecked(streams.Items.IndexOf(t), true);
                    Check(streams.CheckedItems.Count == 2, "two-stream selection limit");
                    await Act(StartWatch);
                    Check(player != null, "viewer launch");
                    Check(compactTiles && tiles.Controls.Count==2 && tiles.Controls.Cast<Control>().Any(c=>c.AccessibleName=="Synthetic friend") &&
                          tiles.Controls.Cast<Control>().Any(c=>c.AccessibleName==currentMember.display_name),
                        "the viewer and the other listener remain visible in the stream filmstrip");
                    string marker = Path.Combine(profiles,"player-check.txt");
                    for (int i = 0; i < 50 && !File.Exists(marker); i++) await Task.Delay(50);
                    string versions = String.Join(",", published.Take(2).Select(t => t.generation));
                    Check(File.Exists(marker) && File.ReadAllText(marker) == room.channel_id + "|21,22|" + versions+"|"+playbackStage.Handle, "viewer uses selected tracks and stage window");
                    var watching=player;
                    compose.Text="Draft while watching";
                    await Act(()=>OpenTextChannel(selected));
                    Check(!viewingVoice && player==watching && voiceConnected && compose.Text=="Draft while watching","text preserves the active viewer and session");
                    Press(dockChannel);
                    Check(viewingVoice && player==watching && voiceConnected,"dock returns to the same viewer");
                    using (var child = Process.GetProcessById(player.Id)) {
                        CloseMember();
                        Check(child.WaitForExit(3000) && player == null, "disconnect stops viewer");
                    }
                }
                finally {
                    fixture.StandardInput.Close();
                    if (!fixture.WaitForExit(5000)) { fixture.Kill(); fixture.WaitForExit(); }
                }
            }
            await client.Call<object>(friend,"account",new {op="leave_workspace",client_id="desktop-watching"});
            await Act(() => OpenMember(owner));
            Check(!viewingVoice && mediaRoom==null && tiles.Controls.Count==0 && streams.Items.Count==0, "room departure");
        }
    }

    internal static class DesktopCheck
    {
        [System.Runtime.InteropServices.DllImport("user32.dll",CharSet=System.Runtime.InteropServices.CharSet.Unicode)]
        static extern IntPtr GetProp(IntPtr hwnd,string key);
        [STAThread]
        static int Main(string[] args)
        {
            if (MediaCheck.Run(args)) return 0;
            if (args.Length == 8 && args[0] == "watch" && args[4] == "--generations" && args[6]=="--embed") {
                var parent=new IntPtr(long.Parse(args[7]));
                if(GetProp(parent,"Noise.PlaybackHost")==IntPtr.Zero)return 3;
                var window=new NativeWindow();
                window.CreateHandle(new CreateParams {Parent=parent,Style=0x50000000,Width=80,Height=60,Caption="Synthetic playback"});
                File.WriteAllText(Path.Combine(Path.GetDirectoryName(args[1]), "player-check.txt"), args[2] + "|" + args[3] + "|" + args[5]+"|"+args[7]);
                Application.Run();
                return 0;
            }
            if (args.Length != 1) return 2;
            string link = Console.In.ReadToEnd().Trim();
            Dpi.EnableAwareness();
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            int code = 1;
            using (var form = new ChatForm(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "noise-probe.exe"), args[0], Application.ExecutablePath))
            {
                var handle = form.Handle;
                form.BeginInvoke(new Action(async () => {
                    try {
                        await form.Exercise(link);
                        Console.WriteLine("Passed hidden Windows Forms check: brand, themes, hosted server, grouped channels, profile and shared icons, invites, private room filtering, live presence, media helper launch and stop, push-to-talk, receive-only audio, file and image transfer, Unicode chat, retry, drafts, sign-in, revocation, pin mismatch.");
                        code = 0;
                    }
                    catch (Exception e) {
                        Console.Error.WriteLine(e.Message.StartsWith("Desktop check failed at ") || e.Message.StartsWith("Timed out checking ") ? e.Message : "Desktop check failed ("+e.GetType().Name+"). " + e.StackTrace);
                    }
                    finally { Application.ExitThread(); }
                }));
                Application.Run();
            }
            return code;
        }
    }
}
