//! Actions-only direct mixed CREATE dialogue on the already owned Common peer.
use super::*;
use n::group_owner_only_test_support::{UID,GROUP};
use crate::platform::db::Database;

#[derive(Clone,Copy,PartialEq,Eq)]
pub(crate) enum WriteFlow{ConfirmedRead,ConfirmedOnly,Rejected,ReadRejected,Abort,LostReply}
pub(crate) struct ReplyGate{pub sent:oneshot::Sender<()>,pub release:oneshot::Receiver<()>}
pub(crate) struct WriteDialogue{flow:WriteFlow,db:Arc<Database>,line:String,create:Option<i32>,read:Option<i32>,admin:bool,before_reply:Option<ReplyGate>}
impl WriteDialogue{
    pub(in super::super) fn new(flow:WriteFlow,db:Arc<Database>,line:String)->Self{Self{flow,db,line,create:None,read:None,admin:false,before_reply:None}}
    pub(crate) fn new_admin(flow:WriteFlow,db:Arc<Database>,line:String,before_reply:Option<ReplyGate>)->Self{Self{admin:true,before_reply,..Self::new(flow,db,line)}}
    pub(super) fn expect_no_create_close(&self)->bool{self.flow==WriteFlow::Abort}
    pub(super) fn finish(&self,closed:bool){
        assert_eq!(closed,matches!(self.flow,WriteFlow::Abort|WriteFlow::LostReply));
        assert_eq!(self.create.is_some(),self.flow!=WriteFlow::Abort);
        assert_eq!(self.read.is_some(),matches!(self.flow,WriteFlow::ConfirmedRead|WriteFlow::ReadRejected));
    }
    /// Returns true only for the planned server-side loss after a complete CREATE.
    pub(super) async fn respond(&mut self,peer:&mut CommonPeer,frame:&[u8])->bool{
        let req=decode_request(&frame[1..]).unwrap();
        assert_eq!(req.metadata.len(),2);assert_eq!(req.metadata.iter().find(|p|p.key==b"id").unwrap().value,b"#Group");
        assert_eq!(req.metadata.iter().find(|p|p.key==b"token").unwrap().value,b"fixture-auth");
        let mut r=Reader::versioned(req.arguments).unwrap();
        if req.method==b"createOrganize.GroupServer.Group"{
            assert!(self.flow!=WriteFlow::Abort&&self.create.replace(req.call_id).is_none(),"at most one authorized CREATE");
            assert_eq!(r.u32().unwrap(),4);
            for(label,first)in[(b"7_9".as_slice(),b"first".as_slice()),(b"008_1",b"first"),(b"[uid:33_7]",b"first"),(UID,b"fixture-account")]{
                assert_eq!(r.bytes().unwrap(),label);assert_eq!(r.u32().unwrap(),0);
                assert_eq!(r.bytes().unwrap(),first);assert_eq!(r.bytes().unwrap(),b"");assert!(r.properties().unwrap().is_empty());
            }
            assert_eq!(r.properties().unwrap(),[
                RpcProperty{key:b"Group.Org.Name",value:b"team"},RpcProperty{key:b"Group.Org.Type",value:b"DiscussionGroup"}]);r.finish().unwrap();
            let physical=n::group_create::digest(&[b"original-relation-args-v1",req.arguments]);
            let (state,request,draft_count,same,stored):(i64,i32,i64,bool,Vec<u8>)=self.db.with_conn(|c|c.query_row(
                "SELECT w.state,w.request_id,d.initial_members,i.body_hash=d.body_hash,w.arguments_hash FROM app_voice_relation_writes w JOIN app_voice_relation_intents i ON i.write_id=w.id JOIN app_voice_group_creations d ON d.intent_id=i.id AND d.write_id=w.id WHERE w.line_id=?1 AND i.state=1 AND i.user_nonce=w.user_nonce AND d.group_id IS NULL AND d.reply_hash IS NULL",
                [&self.line],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).map_err(|_|"mixed fixture database")).unwrap();
            assert_eq!((state,request,draft_count,same),(0,req.call_id,3,true));assert_eq!(stored.as_slice(),physical.as_slice());
            if self.admin{
                let marked:bool=self.db.with_conn(|c|c.query_row("SELECT EXISTS(SELECT 1 FROM app_voice_group_creations WHERE line_id=?1 AND admin_mixed_hash=body_hash AND write_id IS NOT NULL)",[&self.line],|r|r.get(0)).map_err(|_|"admin mixed fixture marker")).unwrap();
                assert!(marked);
            }
            if self.flow==WriteFlow::LostReply{return true;}
            if let Some(gate)=self.before_reply.take(){gate.sent.send(()).unwrap();gate.release.await.unwrap();}
            let mut w=Writer::new();w.boolean(self.flow!=WriteFlow::Rejected).unwrap();w.bytes(GROUP).unwrap();w.u32(0).unwrap();
            w.bytes(b"private-result").unwrap();w.bytes(b"").unwrap();w.properties(&[]).unwrap();w.i64(-7).unwrap();w.i64(12).unwrap();w.bytes(b"").unwrap();
            peer.send(&[reply(req.call_id,w.finish().expose_to_transport())]).await;
        }else{
            assert_eq!(req.method,b"getPropsPrefixs.GroupServer.Group");
            assert!(matches!(self.flow,WriteFlow::ConfirmedRead|WriteFlow::ReadRejected));
            assert!(req.call_id>self.create.unwrap()&&self.read.replace(req.call_id).is_none());
            assert_eq!(r.bytes().unwrap(),GROUP);assert_eq!(r.u32().unwrap(),1);assert_eq!(r.bytes().unwrap(),b"");r.finish().unwrap();
            let committed:bool=self.db.with_conn(|c|c.query_row("SELECT EXISTS(SELECT 1 FROM app_voice_group_creations d JOIN app_voice_relation_writes w ON d.write_id=w.id WHERE d.line_id=?1 AND d.group_id=?2 AND d.reply_hash IS NOT NULL AND w.state=1 AND w.request_id=?3)",
                rusqlite::params![self.line,GROUP,self.create],|r|r.get(0)).map_err(|_|"mixed fixture committed reply")).unwrap();
            assert!(committed,"independent READ only after successful durable CREATE result");
            let ok=self.flow==WriteFlow::ConfirmedRead;let mut w=Writer::new();w.boolean(ok).unwrap();
            if ok{w.properties(&[RpcProperty{key:b"Group.Org.Name",value:b"server-value"}]).unwrap();}else{w.properties(&[]).unwrap();}
            w.bytes(b"").unwrap();peer.send(&[reply(req.call_id,w.finish().expose_to_transport())]).await;
        }
        false
    }
}
