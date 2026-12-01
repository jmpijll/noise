using System;
using System.IO;
using System.Linq;
using System.Net;
using System.Net.Sockets;
using System.Threading.Tasks;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm
    {
        internal async Task CheckHostedServer(string secondMembership)
        {
            string root=Path.Combine(profiles,"hosted-client-check");
            string probe=Path.Combine(AppDomain.CurrentDomain.BaseDirectory,"noise-probe.exe");
            using(var owner=new ChatForm(probe,root)) {
                int port;
                using(var reservation=new UdpClient(new IPEndPoint(IPAddress.Loopback,0)))
                    port=((IPEndPoint)reservation.Client.LocalEndPoint).Port;
                var options=new LocalHostOptions { Name="Synthetic LAN",OwnerName="Fixture owner",Address="127.0.0.1",Port=port };
                Exception failure=null;
                try {
                    string path=await owner.StartLocalHost(options);
                    var known=owner.KnownServers();
                    Check(known.Count==1 && known.Single().Value.Name=="Synthetic LAN","server name and fingerprint in chooser");
                    await owner.OpenMember(path);
                    Check(owner.currentServerLabel.Text.Contains("Synthetic LAN") && owner.inviteFriend.Enabled,"connected server identity");
                    string invite=await owner.client.CreateInvite(path,DateTimeOffset.UtcNow.AddMinutes(5),1);
                    Check(invite.StartsWith("noise://"+options.Endpoint+"/join#"),"local server native friend invite");
                    var guestFile=await owner.client.Join(invite,"Synthetic guest");
                    var guest=await owner.client.Call<Member>(guestFile,"account",new {op="whoami"});
                    Check(guest.rank=="member","native friend joins bundled server");
                    owner.CloseMember();
                    await owner.HostCommand("host-stop",owner.HostIdentity);
                    Check((await owner.LocalStatus()).state=="stopped","stop bundled server");
                    Check((await owner.StartLocalHost(owner.LocalOptions()))==path,"restart preserves owner identity");
                    owner.RememberServer(DescribeServer(path),"Gaming");
                    Check(owner.KnownServers().Single().Value.Name=="Gaming","renamed server survives refresh");
                    var second=DescribeServer(secondMembership);
                    owner.RememberServer(second,"Second server");
                    Check(owner.KnownServers().Count==2,"two pinned servers remain distinct");
                    await owner.SwitchServer(second);
                    Check(owner.serverRail.Controls.Count==3 && owner.serverRail.Controls[2]==owner.addServerButton &&
                        owner.serverRail.Controls[second.Pin].Tag as string=="active-server","two saved server tiles followed by add and selected indicator");
                    Check(owner.serverRail.Controls[second.Pin].ContextMenuStrip.Items.Cast<System.Windows.Forms.ToolStripItem>().Any(item=>item.Text=="Disconnect from server"),"current server context disconnect");
                    Check(owner.membership==secondMembership && owner.currentServerLabel.Text.Contains("Second server"),"switch to second pinned server");
                    await owner.SwitchServer(DescribeServer(path));
                    Check(owner.membership==path && owner.currentServerLabel.Text.Contains("Gaming"),"switch back to renamed first server");
                    owner.CloseMember();
                } catch(Exception err) { failure=err; }
                if(Directory.Exists(owner.HostIdentity) && (await owner.LocalStatus()).state=="running")
                    await owner.HostCommand("host-stop",owner.HostIdentity);
                if(failure!=null) System.Runtime.ExceptionServices.ExceptionDispatchInfo.Capture(failure).Throw();
            }
        }
    }
}
