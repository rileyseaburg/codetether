use codetether_api::{forgejo::{client::Client,commit_status::{CommitStatus,CONTEXT},publisher::Error},http,json::{self,Object,Value}};
use std::{io::{BufReader,Write},net::TcpListener,thread};
const SHA:&str="1234567890123456789012345678901234567890";
fn status()->CommitStatus {CommitStatus::new("success","Harvester review: approved","https://forgejo.example/pr/9").unwrap()}
fn receipt()->Object {Object::from([
    ("id".into(),7_u64.into()),("context".into(),Value::String(CONTEXT.into())),
    ("status".into(),Value::String("success".into())),
    ("description".into(),Value::String("Harvester review: approved".into())),
    ("target_url".into(),Value::String("https://forgejo.example/pr/9".into())),
])}
fn serve(rows:Vec<(u16,Value)>)->(Client,thread::JoinHandle<()>) {
    let listener=TcpListener::bind("127.0.0.1:0").unwrap();
    let client=Client::new(listener.local_addr().unwrap(),"synthetic","owner/repo",1).unwrap();
    let handle=thread::spawn(move || {
        for (index,(code,row)) in rows.into_iter().enumerate() {
            let (socket,_)=listener.accept().unwrap();
            let mut reader=BufReader::new(socket);
            let request=http::read_request(&mut reader).unwrap();
            assert_eq!(request.header_values("authorization").next(),Some(b"token synthetic".as_slice()));
            if request.method=="POST" {
                assert_eq!(request.target,format!("/api/v1/repos/owner/repo/statuses/{SHA}"));
                let Value::Object(p)=json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap() else {panic!()};
                assert_eq!(p["state"],Value::String("success".into()));
                assert_eq!(p["context"],Value::String(CONTEXT.into()));
                assert_eq!(p["description"],Value::String("Harvester review: approved".into()));
                assert_eq!(p["target_url"],Value::String("https://forgejo.example/pr/9".into()));
            } else {
                assert_eq!(request.method,"GET");
                assert_eq!(request.target,format!("/api/v1/repos/owner/repo/commits/{SHA}/status?page={}&limit=50",index+1));
            }
            let body=json::encode(&row);
            write!(reader.get_mut(),"HTTP/1.1 {code} Response\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    (client,handle)
}
fn page(rows:Vec<Value>)->Value {Value::Object(Object::from([
    ("sha".into(),Value::String(SHA.into())),("total_count".into(),1_u64.into()),("statuses".into(),Value::Array(rows))
]))}
#[test]
fn post_requires_created_exact_receipt_and_never_retries() {
    for code in [200,201,400,500] {
        let (client,server)=serve(vec![(code,Value::Object(receipt()))]);
        let result=client.create_commit_status(SHA,&status(),||Ok(()));
        if code==201 {assert_eq!(result.unwrap(),7)}else{assert!(matches!(result,Err(Error::OutcomeUnknown)))}
        server.join().unwrap();
    }
    for key in ["context","status","description","target_url","id"] {
        let mut row=receipt();row.insert(key.into(),Value::String("wrong".into()));
        let (client,server)=serve(vec![(201,Value::Object(row))]);
        assert!(matches!(client.create_commit_status(SHA,&status(),||Ok(())),Err(Error::OutcomeUnknown)));
        server.join().unwrap();
    }
}
#[test]
fn reconcile_only_current_matching_context_with_complete_scan() {
    for (key,value) in [("status","success"),("status","pending"),("target_url","https://other.example/pr"),("description","old"),("context","Other")] {
        let mut row=receipt();row.insert(key.into(),Value::String(value.into()));
        let (client,server)=serve(vec![(200,page(vec![Value::Object(row)])),(200,page(vec![]))]);
        assert_eq!(client.find_commit_status(SHA,&status(),||Ok(())).unwrap(),if key=="status" && value=="success" {Some(7)}else{None});
        server.join().unwrap();
    }
}
#[test]
fn authorization_and_validation_precede_network() {
    let client=Client::new("127.0.0.1:9".parse().unwrap(),"synthetic","owner/repo",1).unwrap();
    assert!(matches!(client.create_commit_status(SHA,&status(),||Err(Error::Invalid)),Err(Error::Invalid)));
    assert!(matches!(client.find_commit_status(SHA,&status(),||Err(Error::Invalid)),Err(Error::Invalid)));
    assert!(matches!(client.create_commit_status("../other",&status(),||Ok(())),Err(Error::Invalid)));
    assert!(CommitStatus::new("approved","text","https://example.test/pr").is_err());
    assert!(CommitStatus::new("success","bad\ntext","https://example.test/pr").is_err());
}
