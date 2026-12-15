// Loopback-only checks for the synthetic media links, with no browser or host.
import assert from 'node:assert/strict';
import test from 'node:test';
import dgram from 'node:dgram';
import { once } from 'node:events';
import { makeTestDownlink, makeTestUplink } from './browser/test-downlink.mjs';
import { motionOptions } from './browser/quality-motion.mjs';

test('one-way latency, loss and caps are independent and incompatible modes fail early', () => {
  const opts=(...args)=>motionOptions(['--motion',...args]);
  const input=opts('--up-leg-ms=8','--leg-ms=12','--up-loss-bp=20','--loss-bp=10',
    '--uplink-kbps=8000','--downlink-kbps=6000');
  assert.deepEqual([input.upLegMs,input.legMs,input.upLossBp,input.lossBp,input.uplink,input.downlink],
    [8,12,20,10,8000,6000]);
  assert.equal(opts('--up-burst-ms=100').upBurstMs,100);
  for(const arg of ['--up-leg-ms=101','--uplink-kbps=NaN','--up-loss-bp=-1','--loss-bp=1001',
    '--up-loss-bp=0.1','--up-burst-ms=1001']) assert.throws(()=>opts(arg));
  assert.throws(()=>opts('--up-burst-ms=100','--loss-bp=20'));
  assert.throws(()=>opts('--uplink-kbps=8000','--burst-ms=50'));
  assert.throws(()=>opts('--up-loss-bp=1','--switch-height=1080'));
  assert.throws(()=>opts('--uplink-kbps=2000','--seconds=120'));
});

for(const [name,make,up] of [['publisher',makeTestUplink,true],['viewer',makeTestDownlink,false]]) {
  test(name+' link only shapes media, counts injected and tail drops separately and releases', {timeout:5000}, async t=>{
    const ip='127.0.0.1';
    const bind=async()=>{
      const s=dgram.createSocket('udp4');
      t.after(()=>s.close());
      s.bind(0,ip);
      await once(s,'listening');
      return s;
    };
    const browser=await bind(),server=await bind();
    const proxy=await make({ip,port:server.address().port},Date.now,2);
    t.after(()=>proxy.close());
    const hello=once(server,'message');
    const toHost=data=>browser.send(data,proxy.link.proxyPort,ip);
    toHost(Buffer.from([0]));
    const [,peer]=await hello;
    const toClient=data=>server.send(data,peer.port,ip);
    const [media,feedback,receiver,other]=up ?
      [toHost,toClient,server,browser] : [toClient,toHost,browser,server];
    const received=[],returned=[];
    receiver.on('message', data=>received.push(data[0]));
    other.on('message', data=>returned.push(data[0]));
    const series=async(send,dest)=>{
      const done=new Promise(resolve=>{
        const handle=data=>{
          if(data[0]===11) {dest.off('message',handle);resolve();}
        };
        dest.on('message',handle);
      });
      for(let i=1;i<=11;i++) send(Buffer.from([i]));
      await done;
    };
    proxy.measureAndSet(0,0,1000);
    await series(media,receiver);
    await series(feedback,other);
    const isolated=proxy.measureAndSet(100);
    assert.deepEqual(received,[1,2,3,4,5,6,7,8,9,11]);
    assert.deepEqual(returned,[1,2,3,4,5,6,7,8,9,10,11]);
    assert.equal(isolated.injectedDrops,1);
    assert.equal(isolated.offeredPackets,11);
    assert.equal(isolated.p95QueueMs,0);
    const next=once(receiver,'message');
    media(Buffer.alloc(1000)); // 80 ms at 100 kbps exceeds the 65 ms FIFO
    media(Buffer.from([12]));
    assert.equal((await next)[0][0],12);
    const congested=proxy.measureAndSet(0);
    assert.equal(congested.overflowDrops,1);
    assert.equal(congested.injectedDrops,0);
    assert.equal(congested.p95QueueMs,1);
    const large=once(receiver,'message');
    media(Buffer.alloc(1000));
    assert.equal((await large)[0].length,1000);
    assert.equal(proxy.measureAndSet(0).droppedPackets,0);
  });
}
