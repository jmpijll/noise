using System;
using System.Collections.Generic;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows.Forms;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm
    {
        readonly FlowLayoutPanel serverRail=new BufferedFlowPanel {
            Dock=DockStyle.Fill, Tag="server-rail", AutoScroll=true, WrapContents=false, FlowDirection=FlowDirection.TopDown,
            Margin=Padding.Empty,Padding=Dpi.Pad(0,10,0,12),AccessibleName="Servers"
        };
        readonly Button addServerButton=ButtonFor("+");
        sealed class ServerEntry
        {
            public string Pin, Path, Address, Alias;
            public string Name { get { return String.IsNullOrWhiteSpace(Alias) ? Address : Alias; } }
        }
        string CatalogPath { get { return Path.Combine(profiles,"servers.json"); } }
        static readonly JavaScriptSerializer serverJson = new JavaScriptSerializer();
        static ServerEntry DescribeServer(string path)
        {
            if (String.IsNullOrWhiteSpace(path)) return null;
            try {
                var f = new FileInfo(path);
                if (!f.Exists || f.Length > 4096) return null;
                var row = serverJson.Deserialize<Dictionary<string,object>>(File.ReadAllText(f.FullName));
                if (row == null || !row.ContainsKey("pin") || !row.ContainsKey("address") || !row.ContainsKey("session")) return null;
                string pin = row["pin"] as string, address = row["address"] as string, session = row["session"] as string;
                if (pin == null || pin.Length != 64 || !pin.All(Uri.IsHexDigit) || String.IsNullOrEmpty(session) ||
                    String.IsNullOrWhiteSpace(address) || address.Length > 260 || address.Any(Char.IsControl)) return null;
                return new ServerEntry { Pin=pin.ToLowerInvariant(), Address=address, Path=f.FullName };
            } catch (IOException) {} catch (UnauthorizedAccessException) {} catch (ArgumentException) {} catch (InvalidOperationException) {}
            return null;
        }
        Dictionary<string,ServerEntry> KnownServers()
        {
            var servers = new Dictionary<string,ServerEntry>(StringComparer.OrdinalIgnoreCase);
            if (!Directory.Exists(profiles)) return servers;
            try {
                if (File.Exists(CatalogPath) && new FileInfo(CatalogPath).Length <= 1024*1024) {
                    var records = serverJson.Deserialize<List<ServerEntry>>(File.ReadAllText(CatalogPath));
                    foreach (var item in records ?? new List<ServerEntry>()) {
                        var saved = item == null ? null : DescribeServer(item.Path);
                        if (saved == null || saved.Pin != item.Pin) continue;
                        saved.Alias = item.Alias; servers[saved.Pin] = saved;
                    }
                }
            } catch (IOException) {} catch (UnauthorizedAccessException) {} catch (ArgumentException) {} catch (InvalidOperationException) {}
            foreach (var path in Directory.GetFiles(profiles,"*.json").OrderByDescending(File.GetLastWriteTimeUtc)) {
                if (String.Equals(path,CatalogPath,StringComparison.OrdinalIgnoreCase)) continue;
                var saved = DescribeServer(path);
                if (saved != null && !servers.ContainsKey(saved.Pin)) servers.Add(saved.Pin,saved);
            }
            return servers;
        }
        static void SaveLocalJson(string path, object value)
        {
            Directory.CreateDirectory(Path.GetDirectoryName(path));
            string temp = path+"."+Guid.NewGuid().ToString("N")+".tmp";
            try {
                File.WriteAllText(temp,serverJson.Serialize(value));
                if (File.Exists(path)) File.Replace(temp,path,null);
                else File.Move(temp,path);
            } finally { if (File.Exists(temp)) File.Delete(temp); }
        }
        void RememberServer(ServerEntry active, string newName)
        {
            var servers = KnownServers();
            ServerEntry prior;
            if (servers.TryGetValue(active.Pin,out prior)) active.Alias = prior.Alias;
            if (newName != null) active.Alias = newName.Trim();
            servers[active.Pin] = active;
            // Catalogue only paths and public host metadata. Membership files retain the tokens.
            SaveLocalJson(CatalogPath,servers.Values.Select(s=>new {s.Pin,s.Path,s.Address,s.Alias}).ToArray());
        }
        Control BuildServerRail()
        {
            serverRail.Paint+=(s,e)=>{
                if(palette==null)return;
                e.Graphics.SmoothingMode=System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
                using(var edge=new Pen(palette.Hairline))
                    e.Graphics.DrawLine(edge,serverRail.Width-1,0,serverRail.Width-1,serverRail.Height);
                var active=serverRail.Controls.Cast<Control>().FirstOrDefault(c=>c.Tag as string=="active-server");
                if(active!=null)
                    using(var bar=new SolidBrush(palette.Accent))
                    using(var pill=Rounded(new Rectangle(-3,active.Top+(active.Height-20)/2,6,20),6))
                        e.Graphics.FillPath(bar,pill);
                if(addServerButton.Visible && serverRail.Controls.Count>1)
                    using(var div=new Pen(palette.Hairline)) {
                        int y=addServerButton.Top-6;
                        e.Graphics.DrawLine(div,(serverRail.Width-22)/2,y,(serverRail.Width+22)/2,y);
                    }
            };
            addServerButton.AccessibleName="Add a server";addServerButton.Tag="add-server";
            addServerButton.AutoSize=false;addServerButton.Size=Dpi.Sz(34,34);addServerButton.Padding=Padding.Empty;
            addServerButton.Margin=Dpi.Pad(9,6,9,4);addServerButton.Font=fontSmallBold;
            shellTips.SetToolTip(addServerButton,"Add a server");
            addServerButton.Click+=(s,e)=>ShowAddServerMenu();
            return serverRail;
        }
        static string ServerInitials(string name)
        {
            var words=name.Split(new[]{' ','.',':','-'},StringSplitOptions.RemoveEmptyEntries);
            if(words.Length==0)return "?";
            return String.Concat(words.Take(2).Select(w=>System.Globalization.StringInfo.GetNextTextElement(w))).ToUpperInvariant();
        }
        void UpdateServerRail()
        {
            var active=DescribeServer(membership);
            if(active!=null) {
                try{ RememberServer(active,null); }
                catch(IOException){} catch(UnauthorizedAccessException){}
            }
            currentServerLabel.Text=active==null ? "" : active.Name;
            serverPaneMenu.Text=active==null ? "Channels" : active.Name;
            serverPaneMenu.AccessibleName=active==null?"Server menu":"Server menu, "+active.Name;
            serverPaneMenu.Enabled=active!=null;
            serverPaneMenu.Invalidate();
            currentServerLabel.AccessibleName=active==null ? "Server" : "Current server: "+active.Name;
            welcomeGear.Visible=active==null;
            UpdateBreadcrumbs();
            serverRail.SuspendLayout();
            // The add button survives membership refreshes; transient menus are owned by their tiles.
            serverRail.Controls.Remove(addServerButton);
            foreach(Control c in serverRail.Controls.Cast<Control>().ToArray())c.Dispose();
            foreach(var item in KnownServers().Values.OrderBy(v=>v.Name,StringComparer.CurrentCultureIgnoreCase)) {
                var target=item;
                bool current=active!=null && target.Pin==active.Pin;
                var tile=ButtonFor(ServerInitials(target.Name));tile.Name=target.Pin;
                tile.AccessibleName=target.Name+(current ? ", current server" : ", switch server");
                tile.Tag=current?"active-server":"server";tile.AutoSize=false;tile.Size=Dpi.Sz(34,34);
                tile.Font=fontMetaBold;tile.Padding=Padding.Empty;
                tile.Margin=Dpi.Pad(9,0,9,8);
                shellTips.SetToolTip(tile,target.Name+(target.Alias==null?"":" · "+target.Address));
                tile.Click+=async(s,e)=>{
                    if(current){ShowCurrentServerMenu(tile);return;}
                    if(busy || !CanLeaveServer())return;
                    await Act(()=>TrySwitchServer(target));
                };
                var menu=ServerMenu(target,current);tile.ContextMenuStrip=menu;
                tile.Disposed+=(s,e)=>menu.Dispose();
                serverRail.Controls.Add(tile);
            }
            serverRail.Controls.Add(addServerButton);serverRail.ResumeLayout(true);serverRail.Invalidate();
            if(palette!=null)PaintControls(serverRail,palette.ServerRail);
            RefreshVoiceDock();
        }
        void ShowCurrentServerMenu(Control anchor)
        {
            var tile=serverRail.Controls.Cast<Control>().FirstOrDefault(c=>c.Tag as string=="active-server");
            if(tile!=null && tile.ContextMenuStrip!=null)tile.ContextMenuStrip.Show(anchor,new Point(0,anchor.Height));
        }
        ContextMenuStrip ServerMenu(ServerEntry target,bool current)
        {
            var menu=ShellMenu();
            if(current) {
                menu.Items.Add("Settings",null,(s,e)=>OpenSettings("Connection"));
                menu.Items.Add(new ToolStripSeparator());
            }
            menu.Items.Add("Rename on this device…",null,(s,e)=>RenameServer(target));
            if(current) menu.Items.Add("Disconnect from server",null,(s,e)=>DisconnectFromServer());
            return menu;
        }
        ContextMenuStrip ShellMenu()
        {
            var menu=new ContextMenuStrip {ShowImageMargin=false,Font=Font};
            menu.Opening+=(s,e)=>{
                menu.BackColor=palette.Raised;menu.ForeColor=palette.Text;
                menu.Renderer=new ToolStripProfessionalRenderer(new MenuPalette(palette));
                foreach(ToolStripItem item in menu.Items)item.ForeColor=palette.Text;
            };
            return menu;
        }
        sealed class MenuPalette : ProfessionalColorTable {
            readonly Palette palette;
            public MenuPalette(Palette palette){this.palette=palette;}
            public override Color MenuItemSelected{get{return palette.Field;}}
            public override Color MenuBorder{get{return palette.Line;}}
            public override Color MenuItemBorder{get{return palette.Link;}}
            public override Color ToolStripDropDownBackground{get{return palette.Raised;}}
            public override Color SeparatorDark{get{return palette.Line;}}
            public override Color SeparatorLight{get{return palette.Line;}}
        }
        void DisconnectFromServer()
        {
            if(!busy && membership!=null && CanLeaveServer())CloseMember();
        }
        bool CanLeaveServer(IWin32Window owner=null)
        {
            if (membership == null) return true;
            bool pending = !String.IsNullOrEmpty(compose.Text) || drafts.Any(d=>!String.IsNullOrEmpty(d.Value.Body)) ||
                stagedFiles.Any(d=>d.Value.Count!=0);
            return !pending || MessageBox.Show(owner ?? this,"Discard your unsent drafts on this server and continue?",
                "Unsent drafts",MessageBoxButtons.YesNo,MessageBoxIcon.Question) == DialogResult.Yes;
        }
        async Task SwitchServer(ServerEntry target)
        {
            // A disconnected destination must leave the current workspace and call usable.
            if(target==null)throw new IOException("The saved membership could not be opened.");
            await OpenMember(target.Path);
        }
        async Task TrySwitchServer(ServerEntry target)
        {
            try{await SwitchServer(target);}
            catch(IOException ex){status.Text=ex.Message;}
        }
        void ShowAddServerMenu()
        {
            if(busy)return;
            var menu=ShellMenu();
            menu.Closed+=(s,e)=>BeginInvoke(new Action(menu.Dispose));
            menu.Items.Add("Join a server…",null,async(s,e)=>await ShowJoinServer());
            menu.Items.Add("Host a server…",null,(s,e)=>ShowLocalHost());
            menu.Show(addServerButton,addServerButton.Width,0);
        }
        async Task ShowJoinServer()
        {
            if(busy)return;
            if(membership==null){ShowEntry(EntryMode.Invite,true);return;}
            using(var dialog=new Form {Text="Join a server",Font=Font,AutoScaleMode=AutoScaleMode.None,ClientSize=Dpi.Sz(424,316),
                FormBorderStyle=FormBorderStyle.None,ShowInTaskbar=false,StartPosition=FormStartPosition.CenterParent}) {
                var layout=Stack();layout.Padding=Dpi.Pad(24,12,24,16);
                Append(layout,WorkspaceLabel("Join a server",true));
                var link=new TextBox{UseSystemPasswordChar=true};
                var nick=new TextBox{Text=currentMember.display_name,MaxLength=32};
                EntryInput(layout,"Invite link",link,false);EntryInput(layout,"Your nickname",nick,false);
                var actions=new FlowLayoutPanel {AutoSize=true,Dock=DockStyle.Top,WrapContents=false};
                var join=ButtonFor("Join server");join.Tag="primary";
                var cancel=ButtonFor("Cancel");cancel.DialogResult=DialogResult.Cancel;
                actions.Controls.Add(join);actions.Controls.Add(cancel);Append(layout,actions);
                var note=LabelFor("");note.MaximumSize=Dpi.Sz(375,55);Append(layout,note);
                dialog.Controls.Add(layout);dialog.AcceptButton=join;dialog.CancelButton=cancel;
                PaintControls(dialog,palette.Canvas);
                string path=null;
                bool joining=false;
                dialog.FormClosing+=(s,e)=>{if(joining)e.Cancel=true;};
                join.Click+=async(s,e)=>{
                    if(joining || !CanLeaveServer(dialog))return;
                    joining=true;layout.Enabled=false;note.Text="Joining…";
                    try{path=await client.Join(link.Text,nick.Text);}
                    catch(Exception ex){note.Text=ex.Message;}
                    finally{joining=false;layout.Enabled=true;}
                    if(path!=null)dialog.Close();
                };
                bool resume=timer.Enabled;timer.Stop();
                try {
                    ShowWorkspaceDialog(dialog);
                    if(path!=null)await Act(()=>TrySwitchServer(DescribeServer(path)));
                }finally{if(resume&&!IsDisposed)timer.Start();}
            }
        }
        void RenameServer(ServerEntry active)
        {
            using (var dialog = new Form { Text="Server name", Font=Font, AutoScaleMode=AutoScaleMode.None, StartPosition=FormStartPosition.CenterParent,
                FormBorderStyle=FormBorderStyle.FixedDialog, MaximizeBox=false, MinimizeBox=false, ClientSize=Dpi.Sz(340,132) }) {
                var grid=Stack(); grid.Padding=Dpi.Pad(16);
                var input=new TextBox { Text=active.Alias ?? active.Address, MaxLength=48, Dock=DockStyle.Top, AccessibleName="Server name on this device" };
                Append(grid,LabelFor("Server name on this device")); Append(grid,input);
                var save=ButtonFor("Save"); save.DialogResult=DialogResult.OK; Append(grid,save);
                dialog.Controls.Add(grid); dialog.AcceptButton=save; PaintControls(dialog,palette.Canvas);
                if (dialog.ShowDialog(this)!=DialogResult.OK) return;
                try { RememberServer(active,input.Text); UpdateServerRail(); }
                catch (IOException ex) { MessageBox.Show(this,ex.Message,"Server name"); }
                catch (UnauthorizedAccessException) { MessageBox.Show(this,"Windows denied access to the server list.","Server name"); }
            }
        }
    }
}
