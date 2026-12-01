using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Net;
using System.Net.NetworkInformation;
using System.Net.Sockets;
using System.Text;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm
    {
        sealed class LocalHostOptions
        {
            public string Address="127.0.0.1", Name="My server", OwnerName=Environment.UserName, OwnerFile;
            public int Port=47990;
            public string Endpoint { get { return Address+":"+Port; } }
        }
        sealed class HostReply { public string state, url; public long expires_at; public HostListeners listeners; }
        sealed class HostListeners { public string native; }
        string HostHome { get { return Path.Combine(profiles,"Hosted"); } }
        string HostConfig { get { return Path.Combine(HostHome,"settings.json"); } }
        string HostIdentity { get { return Path.Combine(HostHome,"identity"); } }
        string HostExe { get { return Path.Combine(AppDomain.CurrentDomain.BaseDirectory,"noise-server.exe"); } }
        LocalHostOptions LocalOptions()
        {
            return File.Exists(HostConfig) ? serverJson.Deserialize<LocalHostOptions>(File.ReadAllText(HostConfig)) : new LocalHostOptions();
        }
        Task<string> HostCommand(params string[] args)
        {
            return Task.Run(()=>{
                if (!File.Exists(HostExe)) throw new IOException("Reinstall Noise to restore the bundled server.");
                var info = new ProcessStartInfo(HostExe,String.Join(" ",args.Select(NativeClient.Quote))) {
                    UseShellExecute=false, CreateNoWindow=true, RedirectStandardOutput=true, RedirectStandardError=true,
                    StandardOutputEncoding=Encoding.UTF8, StandardErrorEncoding=Encoding.UTF8 };
                info.EnvironmentVariables["NOISE_NATIVE_TRANSPORT"]="udp";
                using (var child=Process.Start(info)) {
                    var output=child.StandardOutput.ReadToEndAsync();
                    var errors=child.StandardError.ReadToEndAsync();
                    if (!child.WaitForExit(35000)) { try { child.Kill(); } catch(InvalidOperationException) {}
                        throw new IOException("The host took too long to respond. Reopen hosting to check its status."); }
                    string stdout=output.GetAwaiter().GetResult(), detail=errors.GetAwaiter().GetResult();
                    if (child.ExitCode!=0) {
                        if (detail.Contains("already_bootstrapped")) throw new IOException("This server already has an owner. Open its saved membership or sign in with that account.");
                        throw new IOException("Could not "+args[0]+" the local host. Check the address and port, or see "+Path.Combine(HostIdentity,"host.log")+".");
                    }
                    return stdout.Trim();
                }
            });
        }
        async Task<HostReply> LocalStatus()
        {
            if (!Directory.Exists(HostIdentity)) return new HostReply {state="new"};
            return serverJson.Deserialize<HostReply>(await HostCommand("host-status",HostIdentity));
        }
        async Task<string> StartLocalHost(LocalHostOptions next)
        {
            Directory.CreateDirectory(HostHome);
            using (new FileStream(Path.Combine(HostHome,"settings.lock"),FileMode.OpenOrCreate,FileAccess.ReadWrite,FileShare.None)) {
                if (!Directory.Exists(HostIdentity)) await HostCommand("init",HostIdentity);
                var state=await LocalStatus();
                if (state.state=="running" && (state.listeners==null || state.listeners.native!=next.Endpoint))
                    throw new IOException("Stop the server before changing its listen address.");
                var prior=LocalOptions();
                next.OwnerFile=prior.OwnerFile;
                string pending=Path.Combine(HostHome,"bootstrap.json");
                bool needJoin=String.IsNullOrEmpty(next.OwnerFile);
                HostReply claim=null;
                if (needJoin) {
                    if (File.Exists(pending)) claim=serverJson.Deserialize<HostReply>(File.ReadAllText(pending));
                    // Join persists its credential before contacting the server. Recover it if the app
                    // exited after redemption and before recording the owner path.
                    if (claim!=null) {
                        string fingerprint=(await HostCommand("fingerprint",HostIdentity)).Trim();
                        var saved=KnownServers().Values.FirstOrDefault(v=>v.Pin==fingerprint);
                        if (saved!=null && state.state=="running") {
                            try { var me=await client.Call<Member>(saved.Path,"account",new {op="whoami"});
                                if (me.rank=="owner") { next.OwnerFile=saved.Path;needJoin=false; } }
                            catch(IOException) {}
                        }
                    }
                    if (needJoin && (claim==null || claim.expires_at<=DateTimeOffset.UtcNow.ToUnixTimeSeconds())) {
                        claim=serverJson.Deserialize<HostReply>(await HostCommand("bootstrap",HostIdentity,next.Endpoint));
                        SaveLocalJson(pending,claim);
                    }
                }
                SaveLocalJson(HostConfig,next);
                if (state.state!="running") await HostCommand("host-start",HostIdentity,next.Endpoint);
                if (needJoin) {
                    int route=claim.url.IndexOf("/join",StringComparison.Ordinal);
                    if (route<0) throw new IOException("The local host returned an invalid invite.");
                    next.OwnerFile=await client.Join("noise://"+next.Endpoint+claim.url.Substring(route),next.OwnerName);
                    SaveLocalJson(HostConfig,next);
                }
                if (File.Exists(pending)) File.Delete(pending);
                var owner=DescribeServer(next.OwnerFile);
                string expected=(await HostCommand("fingerprint",HostIdentity)).Trim();
                if (owner==null || owner.Pin!=expected) throw new IOException("Open the membership belonging to this local server.");
                if (owner.Address!=next.Endpoint) {
                    var credential=serverJson.Deserialize<Dictionary<string,object>>(File.ReadAllText(owner.Path));
                    credential["address"]=next.Endpoint;
                    SaveLocalJson(owner.Path,credential);
                }
                var actual=await client.Call<Member>(owner.Path,"account",new {op="whoami"});
                if (actual.rank!="owner") throw new IOException("The saved membership does not own this server.");
                RememberServer(DescribeServer(owner.Path),next.Name);
                return next.OwnerFile;
            }
        }
        static IEnumerable<string> LocalAddresses()
        {
            var addresses=new List<string>{"127.0.0.1"};
            try {
                foreach (var adapter in NetworkInterface.GetAllNetworkInterfaces().Where(n=>n.OperationalStatus==OperationalStatus.Up))
                    foreach(var address in adapter.GetIPProperties().UnicastAddresses.Select(a=>a.Address))
                        if (address.AddressFamily==AddressFamily.InterNetwork && !IPAddress.IsLoopback(address)) addresses.Add(address.ToString());
            } catch(NetworkInformationException) {}
            return addresses.Distinct();
        }
        async void ShowLocalHost()
        {
            if (busy) return;
            LocalHostOptions options;
            try { options=LocalOptions(); }
            catch(Exception e) { MessageBox.Show(this,e.Message,"Local server"); return; }
            using (var dialog=new Form { Text="Host a server", Font=Font, ClientSize=new Size(406,410),
                StartPosition=FormStartPosition.CenterParent,FormBorderStyle=FormBorderStyle.FixedDialog,
                MaximizeBox=false,MinimizeBox=false,ShowInTaskbar=false }) {
                var layout=Stack(); layout.Padding=new Padding(20);
                var name=new TextBox {Text=options.Name,MaxLength=48,Dock=DockStyle.Top,AccessibleName="Local server name"};
                var nick=new TextBox {Text=options.OwnerName,MaxLength=32,Dock=DockStyle.Top,AccessibleName="Owner nickname"};
                var addresses=new ComboBox {DropDownStyle=ComboBoxStyle.DropDownList,Dock=DockStyle.Top,AccessibleName="Listen address"};
                var ips=LocalAddresses().ToList();
                foreach(string ip in ips) addresses.Items.Add(ip=="127.0.0.1" ? "This PC only · 127.0.0.1" : "Local network · "+ip);
                addresses.SelectedIndex=Math.Max(0,ips.IndexOf(options.Address));
                var port=new NumericUpDown {Minimum=1,Maximum=65535,Value=options.Port,Dock=DockStyle.Top,AccessibleName="UDP port"};
                foreach(var field in new[]{Tuple.Create("Server name on this device",(Control)name),Tuple.Create("Owner nickname",(Control)nick),
                    Tuple.Create("Listen address",(Control)addresses),Tuple.Create("UDP port",(Control)port)}) {
                    Append(layout,LabelFor(field.Item1));Append(layout,field.Item2);
                }
                var note=LabelFor("Checking server…");note.MaximumSize=new Size(350,0);note.Tag="muted";Append(layout,note);
                var actions=new FlowLayoutPanel {AutoSize=true,Dock=DockStyle.Top,WrapContents=false};
                var start=ButtonFor("Start and connect");start.Tag="primary";
                var stop=ButtonFor("Stop server"); actions.Controls.Add(start);actions.Controls.Add(stop);Append(layout,actions);
                string owner=null; bool operating=false;
                Action<bool> allow=enabled=>{start.Enabled=enabled;stop.Enabled=enabled;name.Enabled=enabled;nick.Enabled=enabled && String.IsNullOrEmpty(options.OwnerFile);};
                allow(false);addresses.Enabled=port.Enabled=false;
                Func<Task> refresh=async ()=>{
                    var state=await LocalStatus(); if(dialog.IsDisposed)return;
                    bool running=state.state=="running";
                    note.Text=running ? "Running at "+state.listeners.native+" over UDP." :
                        "Choose a local network address to let other native clients join. The server keeps running when Noise closes.";
                    allow(true);stop.Enabled=running;start.Text=running?"Connect as owner":"Start and connect";
                    addresses.Enabled=port.Enabled=!running;
                };
                dialog.Shown+=async (sender,e)=>{try { await refresh(); }catch(Exception err){if(!dialog.IsDisposed)note.Text=err.Message;}};
                dialog.FormClosing+=(sender,e)=>{if(operating)e.Cancel=true;};
                start.Click+=async (sender,e)=>{
                    if (String.IsNullOrWhiteSpace(name.Text)||String.IsNullOrWhiteSpace(nick.Text)) {note.Text="Enter a server name and owner nickname.";return;}
                    if (!CanLeaveServer()) return;
                    operating=true;allow(false);addresses.Enabled=port.Enabled=false;note.Text="Starting local server…";
                    string startError=null;
                    try {
                        options.Name=name.Text.Trim();options.OwnerName=nick.Text.Trim();options.Port=(int)port.Value;options.Address=ips[addresses.SelectedIndex];
                        owner=await StartLocalHost(options);
                    } catch(Exception err){startError=err.Message;}
                    if(startError!=null) {
                        try {await refresh();}catch(Exception){allow(true);}
                        note.Text=startError;
                    }
                    operating=false;
                    if(owner!=null)dialog.Close();
                };
                stop.Click+=async (sender,e)=>{
                    if(MessageBox.Show(dialog,"Stop this local server and disconnect its users?","Stop server",MessageBoxButtons.YesNo,MessageBoxIcon.Question)!=DialogResult.Yes)return;
                    allow(false);operating=true;
                    try{
                        await HostCommand("host-stop",HostIdentity);
                        if (membership!=null && String.Equals(membership,options.OwnerFile,StringComparison.OrdinalIgnoreCase)) CloseMember();
                        await refresh();
                    }catch(Exception err){note.Text=err.Message;allow(true);}finally{operating=false;}
                };
                dialog.Controls.Add(layout);dialog.AcceptButton=start;PaintControls(dialog,palette.Canvas);
                // Pause refresh while switching hosts so a timer cannot reconnect the old workspace.
                bool resume=timer.Enabled;timer.Stop();
                try { dialog.ShowDialog(this); if (owner!=null) await Act(async()=>{if(membership!=null)CloseMember();await OpenMember(owner);}); }
                finally{if(resume&&!IsDisposed)timer.Start();}
            }
        }
    }
}
