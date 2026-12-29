-- Graphs that trace_tools_recorded_test.rs serves, written by hand. The test
-- writes the source files of graph snips and adds their hashes.
-- graph: calls
PRAGMA foreign_keys=OFF;
DROP INDEX IF EXISTS idx_edges_url_path;
CREATE TABLE IF NOT EXISTS store_meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);
INSERT OR REPLACE INTO store_meta VALUES ('db_uid','0123456789abcdef'),('mutation_gen','7');
INSERT INTO projects VALUES ('calls','2026-12-23T00:00:00Z','/srv/calls');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,coverage_version,unresolved_calls_complete) VALUES ('calls','2026-12-23T00:00:00Z','full','2026-12-23T00:00:00Z','complete',5,1);
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
-- Two hops of callees and callers, with test files, a cycle and odd names.
('calls',1,'Function','root','calls.app.root','src/app.ts',10,20,'{"self_recursive":true,"recursive":false}'),
('calls',2,'Function','left','calls.app.left','src/app.ts',22,30,'{"self_recursive":false,"recursive":false}'),
('calls',3,'Function','right','calls.util.right','src/util.ts',1,9,'{"recursive":"yes"}'),
('calls',4,'Function','leaf','calls.util.leaf','src/util.ts',11,19,'{'),
('calls',5,'Function','hidden','calls.tests.hidden','tests/hidden.ts',1,9,'{}'),
('calls',6,'Function','below','calls.util.below','src/util.ts',21,29,'{}'),
('calls',7,'Function','caller','calls.cli.caller','src/cli.ts',1,9,'{}'),
('calls',8,'Function','outer','calls.cli.outer','src/cli.ts',11,19,'{}'),
('calls',9,'Function','plain','plain','src/plain.ts',1,9,'{}'),
('calls',10,'Function','sp ace','calls.odd.sp ace','src/odd.ts',1,9,'{}'),
('calls',11,'Function','@utf8:x','@utf8:odd.@utf8:x','src/odd.ts',11,19,'{}'),
('calls',12,'Function','bytes',CAST(X'63616C6C732EFF2E6279746573' AS TEXT),'src/odd.ts',21,29,'{}'),
('calls',13,'Function','größe','calls.größe.größe','src/odd.ts',31,39,'{}'),
('calls',14,'Function','quote','calls.odd.q"uo\te','src/odd.ts',41,49,'{}'),
('calls',15,'Method','upload','calls.odd.S.upload(int,List<a.b>)','src/odd.ts',51,59,'{}'),
('calls',16,'Function','spec_one','calls.spec.one','spec/one.ts',1,9,'{}'),
('calls',17,'Function','t','calls.t.t','src/t.test.ts',1,9,'{}'),
('calls',18,'Function','42','42','src/odd.ts',61,69,'{}'),
-- One symbol as an implementation and its stub.
('calls',20,'Function','fmt','calls.fmt.fmt','src/fmt.ts',5,25,'{"self_recursive":false,"recursive":false}'),
('calls',21,'Function','fmt','calls.fmt_d.fmt','src/fmt.d.ts',3,3,'{"self_recursive":false,"recursive":true}'),
('calls',22,'Function','fmtA','calls.use.fmtA','src/use.ts',1,9,'{}'),
('calls',23,'Function','fmtB','calls.use.fmtB','src/use.ts',11,19,'{}'),
('calls',24,'Function','fmtDown','calls.use.fmtDown','src/use.ts',21,29,'{}'),
-- Names with more than one candidate.
('calls',30,'Function','dup','calls.a.dup','src/a.ts',1,9,'{}'),
('calls',31,'Function','dup','calls.b.dup','src/b.ts',1,20,'{}'),
('calls',32,'Class','Twin','calls.a.Twin','src/a.ts',30,40,'{}'),
('calls',33,'Struct','Twin','calls.b.Twin','src/b.ts',30,40,'{}'),
('calls',34,'Class','Widget','calls.w.Widget','src/w.h',4,4,'{}'),
('calls',35,'Macro','Widget','calls.w.Widget#macro','src/w.h',5,5,'{}'),
('calls',36,'Module','Widget','calls.w.mod','src/w.h',1,900,'{}'),
('calls',37,'Macro','LIMIT','calls.w.LIMIT#macro','src/w.h',7,7,'{}'),
('calls',38,'Function','send','calls.net.S.send(int)','src/net.swift',1,9,'{}'),
('calls',39,'Function','send','calls.net.S.send(String)','src/net.swift',11,11,'{}'),
('calls',40,'Method','close','calls.net.S.close(_:Data)','src/net.swift',21,29,'{}'),
('calls',41,'Function','back','calls.a.back','src/a.ts',50,40,'{}'),
('calls',42,'Class','back','calls.b.back','src/b.ts',50,60,'{}'),
-- Edge properties: strategies, confidences and arguments.
('calls',50,'Function','ev','calls.ev.ev','src/ev.ts',1,9,'{}'),
('calls',51,'Function','e01','calls.ev.e01','src/ev.ts',11,12,'{}'),
('calls',52,'Function','e02','calls.ev.e02','src/ev.ts',11,12,'{}'),
('calls',53,'Function','e03','calls.ev.e03','src/ev.ts',11,12,'{}'),
('calls',54,'Function','e04','calls.ev.e04','src/ev.ts',11,12,'{}'),
('calls',55,'Function','e05','calls.ev.e05','src/ev.ts',11,12,'{}'),
('calls',56,'Function','e06','calls.ev.e06','src/ev.ts',11,12,'{}'),
('calls',57,'Function','e07','calls.ev.e07','src/ev.ts',11,12,'{}'),
('calls',58,'Function','e08','calls.ev.e08','src/ev.ts',11,12,'{}'),
('calls',59,'Function','e09','calls.ev.e09','src/ev.ts',11,12,'{}'),
('calls',60,'Function','e10','calls.ev.e10','src/ev.ts',11,12,'{}'),
('calls',61,'Function','e11','calls.ev.e11','src/ev.ts',11,12,'{}'),
('calls',62,'Function','e12','calls.ev.e12','src/ev.ts',11,12,'{}'),
('calls',63,'Function','e13','calls.ev.e13','src/ev.ts',11,12,'{}'),
('calls',64,'Function','e14','calls.ev.e14','src/ev.ts',11,12,'{}'),
('calls',65,'Function','e15','calls.ev.e15','src/ev.ts',11,12,'{}'),
('calls',66,'Function','broken','calls.ev.broken','src/ev.ts',21,29,'{}'),
('calls',67,'Function','brokenTo','calls.ev.brokenTo','src/ev.ts',31,39,'{}'),
('calls',68,'Function','huge','calls.ev.huge','src/ev.ts',41,49,'{}'),
('calls',69,'Function','hugeTo','calls.ev.hugeTo','src/ev.ts',51,59,'{}'),
-- Every edge type of the trace modes.
('calls',70,'Function','svc','calls.svc.svc','src/svc.ts',1,9,'{}'),
('calls',71,'Function','m01','calls.svc.m01','src/svc.ts',11,12,'{}'),
('calls',72,'Function','m02','calls.svc.m02','src/svc.ts',11,12,'{}'),
('calls',73,'Function','m03','calls.svc.m03','src/svc.ts',11,12,'{}'),
('calls',74,'Function','m04','calls.svc.m04','src/svc.ts',11,12,'{}'),
('calls',75,'Function','m05','calls.svc.m05','src/svc.ts',11,12,'{}'),
('calls',76,'Function','m06','calls.svc.m06','src/svc.ts',11,12,'{}'),
('calls',77,'Function','m07','calls.svc.m07','src/svc.ts',11,12,'{}'),
('calls',78,'Function','m08','calls.svc.m08','src/svc.ts',11,12,'{}'),
('calls',79,'Function','m09','calls.svc.m09','src/svc.ts',11,12,'{}'),
('calls',80,'Function','m10','calls.svc.m10','src/svc.ts',11,12,'{}'),
('calls',81,'Function','m11','calls.svc.m11','src/svc.ts',11,12,'{}'),
('calls',82,'Function','m12','calls.svc.m12','src/svc.ts',11,12,'{}'),
('calls',83,'Function','m13','calls.svc.m13','src/svc.ts',11,12,'{}'),
('calls',84,'Function','m14','calls.svc.m14','src/svc.ts',11,12,'{}'),
('calls',85,'Function','m15','calls.svc.m15','src/svc.ts',11,12,'{}'),
('calls',86,'Function','m16','calls.svc.m16','src/svc.ts',11,12,'{}'),
('calls',87,'Function','m17','calls.svc.m17','src/svc.ts',11,12,'{}'),
('calls',88,'Function','m18','calls.svc.m18','src/svc.ts',11,12,'{}'),
('calls',89,'Function','m19','calls.svc.m19','src/svc.ts',11,12,'{}'),
-- Contracts and their overrides, in two levels. 126 is a test double and 127
-- is no callable. Edge 128 has no node.
('calls',100,'Function','drive','calls.ov.drive','src/ov.ts',1,40,'{}'),
('calls',101,'Method','m1','calls.ov.A.m1','src/ov.ts',41,42,'{}'),
('calls',102,'Method','m2','calls.ov.A.m2','src/ov.ts',41,42,'{}'),
('calls',103,'Method','m3','calls.ov.A.m3','src/ov.ts',41,42,'{}'),
('calls',104,'Method','m4','calls.ov.A.m4','src/ov.ts',41,42,'{}'),
('calls',105,'Method','m5','calls.ov.A.m5','src/ov.ts',41,42,'{}'),
('calls',106,'Method','m6','calls.ov.A.m6','src/ov.ts',41,42,'{}'),
('calls',107,'Method','m7','calls.ov.A.m7','src/ov.ts',41,42,'{}'),
('calls',108,'Method','m8','calls.ov.A.m8','src/ov.ts',41,42,'{}'),
('calls',109,'Method','m9','calls.ov.A.m9','src/ov.ts',41,42,'{}'),
('calls',110,'Method','n1','calls.ov.A.n1','src/ov.ts',41,42,'{}'),
('calls',111,'Method','n2','calls.ov.A.n2','src/ov.ts',41,42,'{}'),
('calls',112,'Method','n3','calls.ov.A.n3','src/ov.ts',41,42,'{}'),
('calls',113,'Method','n4','calls.ov.A.n4','src/ov.ts',41,42,'{}'),
('calls',114,'Class','A','calls.ov.A','src/ov.ts',41,60,'{}'),
('calls',120,'Method','im','calls.ov.C.im','src/ov.ts',61,62,'{}'),
('calls',121,'Method','im','calls.ov.B.im','src/ov.ts',61,62,'{}'),
('calls',122,'Method','im','calls.ov.D.im','src/ov.ts',61,62,'{}'),
('calls',126,'Method','im','calls.ov.T.im','tests/ov.ts',61,62,'{}'),
('calls',127,'Variable','im','calls.ov.V.im','src/ov.ts',61,62,'{}'),
('calls',130,'Function','drive2','calls.ov.drive2','src/ov.ts',70,79,'{}'),
('calls',131,'Method','gone','calls.ov.A.gone','src/ov.ts',80,81,'{}'),
-- Calls the resolver left open.
('calls',140,'Function','u1','calls.cov.u1','src/cov1.ts',10,20,'{}'),
('calls',141,'Function','u2','calls.cov.u2','src/cov2.ts',10,20,'{}'),
('calls',142,'Function','u3','calls.cov.u3','src/cov3.ts',10,20,'{}'),
('calls',143,'Function','u4','calls.cov.u4','src/cov4.ts',10,20,'{}'),
('calls',144,'Function','u5','calls.cov.u5','src/cov5.ts',10,20,'{}'),
('calls',145,'Function','u6','calls.cov.u6','src/cov6.ts',10,20,'{}'),
('calls',146,'Function','u7','calls.cov.u7','src/cov7.ts',10,20,'{}'),
('calls',147,'Function','u8','calls.cov.u8','src/cov8.ts',10,20,'{}'),
('calls',148,'Folder','only_dir','calls.only_dir','only_dir',0,0,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('calls',1,2,'DATA_FLOWS','{"args":[{"e":"flow"}],"strategy":"lsp_x","confidence":0.5}'),
('calls',1,2,'CALLS','{"args":[{"i":0,"e":"a.b"},[1,[2]]],"strategy":"lsp_trait_dispatch","confidence":0.95,"callee":"left"}'),
('calls',1,3,'CALLS','{"args":[],"strategy":"callee_suffix","confidence":0.4,"callee":"right"}'),
('calls',2,4,'CALLS','{"strategy":"unknown","confidence":0}'),
('calls',3,4,'CALLS','{"strategy":"php_self","confidence":1}'),
('calls',3,6,'CALLS','{"strategy":"perl_isa","confidence":0.25}'),
('calls',4,1,'CALLS','{"args":["cycle"]}'),
('calls',1,5,'CALLS','{}'),
('calls',5,6,'CALLS','{}'),
('calls',1,9,'CALLS','{}'),
('calls',1,10,'CALLS','{"args":["x y"]}'),
('calls',1,11,'CALLS','{}'),
('calls',2,12,'CALLS','{}'),
('calls',2,13,'CALLS','{}'),
('calls',2,14,'CALLS','{}'),
('calls',2,15,'CALLS','{}'),
('calls',2,16,'CALLS','{}'),
('calls',2,17,'CALLS','{}'),
('calls',2,18,'CALLS','{}'),
('calls',7,1,'CALLS','{"strategy":"lsp_direct","confidence":0.9}'),
('calls',8,7,'CALLS','{}'),
('calls',8,1,'DATA_FLOWS','{}'),
('calls',5,1,'CALLS','{}'),
('calls',22,20,'CALLS','{}'),
('calls',23,21,'CALLS','{}'),
('calls',22,23,'CALLS','{}'),
('calls',20,24,'CALLS','{}'),
('calls',24,21,'CALLS','{}'),
('calls',50,51,'CALLS','{"args":{"x":[1,2]},"strategy":"lsp_unresolved","confidence":0.0}'),
('calls',50,52,'CALLS','{"args":5,"types":["T"],"strategy":"","confidence":0.7}'),
('calls',50,53,'CALLS','{"strategy":5,"other":"lsp_name","confidence":"0.9"}'),
('calls',50,54,'CALLS','{"strategy":"lsp_a","confidence":-0.5}'),
('calls',50,55,'CALLS','{"strategy":"lsp_a","confidence":0.0000001}'),
('calls',50,56,'CALLS','{"strategy":"lsp_a","confidence":0.000001}'),
('calls',50,57,'CALLS','{"strategy":"lsp_a","confidence":0.123456789}'),
('calls',50,58,'CALLS','{"strategy":"lsp_a","confidence":12345678901234567890}'),
('calls',50,59,'CALLS','{"strategy":"lsp_a","confidence":null}'),
('calls',50,60,'CALLS','{"strategy":"lsp_a"}'),
('calls',50,61,'CALLS','{"strategy" : "fastapi_depends" , "confidence" : 0.85}'),
('calls',50,62,'CALLS','{"strategy":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx","confidence":0.1}'),
('calls',50,63,'CALLS','{"args":["tab\tnew\nline \"q\" größe"],"strategy":"unique_name","confidence":0.6}'),
('calls',50,64,'CALLS','{"args":[1.50,true,null,{"k":[]}],"strategy":"field_type_hint","confidence":100}'),
('calls',50,65,'CALLS','{"args":["12"],"strategy":"service_pattern","confidence":1e3}'),
('calls',66,67,'CALLS','{"args":["a]b"],"strategy":"lsp_a","confidence":0.5}'),
('calls',68,69,'CALLS','{"args":["x"],"strategy":"lsp_a","confidence":1e999}'),
('calls',70,71,'HTTP_CALLS','{}'),
('calls',70,72,'ASYNC_CALLS','{}'),
('calls',70,73,'DATA_FLOWS','{}'),
('calls',70,74,'CALLS','{}'),
('calls',70,75,'CROSS_HTTP_CALLS','{}'),
('calls',70,76,'CROSS_ASYNC_CALLS','{}'),
('calls',70,77,'CROSS_CHANNEL','{}'),
('calls',70,78,'CROSS_GRPC_CALLS','{}'),
('calls',70,79,'CROSS_GRAPHQL_CALLS','{}'),
('calls',70,80,'CROSS_TRPC_CALLS','{}'),
('calls',70,81,'INFRA_MAPS','{}'),
('calls',70,82,'USAGE','{}'),
('calls',70,83,'DEPENDS_ON','{}'),
('calls',70,84,'HANDLES','{}'),
('calls',70,85,'DEFINES','{}'),
('calls',70,86,'DEPLOYS','{}'),
('calls',70,87,'CONNECTS_TO','{}'),
('calls',70,88,'SPAWNS','{}'),
('calls',70,89,'CONFIGURES','{}'),
('calls',100,101,'CALLS','{"callee":"self.m1"}'),
('calls',100,102,'CALLS','{"callee":"$this.m2"}'),
('calls',100,103,'CALLS','{"callee":"super.m3"}'),
('calls',100,104,'CALLS','{"callee":"base.m4"}'),
('calls',100,105,'CALLS','{"callee":"Cls.m5"}'),
('calls',100,106,'CALLS','{"callee":"ns::obj.m6"}'),
('calls',100,107,'CALLS','{"callee":"new thing().m7"}'),
('calls',100,108,'CALLS','{"callee":"bare"}'),
('calls',100,109,'CALLS','{"callee":""}'),
('calls',100,110,'CALLS','{"callee":"f(a.b).n1"}'),
('calls',100,111,'CALLS','{"callee":"obj.x::n2"}'),
('calls',100,112,'CALLS','{"callee":7}'),
('calls',100,113,'CALLS','{"callee":"g(a.b)"}'),
('calls',100,114,'CALLS','{"callee":"obj.a"}'),
('calls',7,103,'CALLS','{"callee":"obj.m3"}'),
('calls',101,104,'CALLS','{"callee":"list[0].m4"}'),
('calls',121,101,'OVERRIDE','{}'),
('calls',120,121,'OVERRIDE','{}'),
('calls',122,101,'OVERRIDE','{}'),
('calls',126,101,'OVERRIDE','{}'),
('calls',127,101,'OVERRIDE','{}'),
('calls',101,120,'OVERRIDE','{}'),
('calls',121,102,'OVERRIDE','{}'),
('calls',121,103,'OVERRIDE','{}'),
('calls',121,104,'OVERRIDE','{}'),
('calls',121,105,'OVERRIDE','{}'),
('calls',121,106,'OVERRIDE','{}'),
('calls',121,107,'OVERRIDE','{}'),
('calls',121,108,'OVERRIDE','{}'),
('calls',121,109,'OVERRIDE','{}'),
('calls',121,110,'OVERRIDE','{}'),
('calls',121,111,'OVERRIDE','{}'),
('calls',121,112,'OVERRIDE','{}'),
('calls',121,113,'OVERRIDE','{}'),
('calls',121,114,'OVERRIDE','{}'),
('calls',130,131,'CALLS','{"callee":"obj.gone"}'),
('calls',128,131,'OVERRIDE','{}'),
('calls',140,2,'CALLS','{}');
INSERT INTO index_coverage VALUES
('calls','src/cov1.ts','unresolved_calls','[{"caller":"calls.cov.u1","leaf":"left","line":12}]'),
('calls','src/cov2.ts','unresolved_calls','[{"caller":"calls.cov.u2","leaf":"nowhere","line":12},{"caller":"calls.cov.u2","leaf":"only_dir","line":12},{"caller":"other","leaf":"left","line":12},{"caller":"calls.cov.u2","leaf":"left","line":21}]'),
('calls','src/cov3.ts','unresolved_calls','[{"caller":"calls.cov.u3","leaf":"nowhere"},{"truncated":true}]'),
('calls','src/cov4.ts','unresolved_calls','{"not":"an array"}'),
('calls','src/cov5.ts','unresolved_calls','[{"caller":"calls.cov.u5","line":0}]'),
('calls','src/cov6.ts','unresolved_calls','[5]'),
('calls','src/cov7.ts','unresolved_calls','[{"caller":"calls.cov.u7","leaf":"left","line":12},{"x":"\ud800"}]'),
('calls','src/cov8.ts','parse_partial','3-4');
INSERT INTO index_unresolved_candidates(project,candidate,rel_path) VALUES
('calls','calls.util.below','src/cov1.ts');
-- graph: legacy
INSERT INTO projects VALUES ('legacy','2026-12-23T00:00:00Z','/srv/legacy');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,coverage_version,unresolved_calls_complete) VALUES ('legacy','2026-12-23T00:00:00Z','full','2026-12-23T00:00:00Z','complete',4,1);
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('legacy',1,'Function','root','legacy.root','a.py',1,9,NULL),
('legacy',2,'Function','one','legacy.one','a.py',11,19,'{}'),
('legacy',3,'Function','two','legacy.two','a.py',21,29,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('legacy',1,2,'CALLS',NULL),('legacy',1,3,'CALLS','{}'),('legacy',3,1,'CALLS','{}');
-- graph: badmeta
CREATE TABLE IF NOT EXISTS store_meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);
INSERT OR REPLACE INTO store_meta VALUES ('db_uid','nothex'),('mutation_gen','7');
INSERT INTO projects VALUES ('badmeta','2026-12-23T00:00:00Z','/srv/badmeta');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('badmeta',1,'Function','root','badmeta.root','a.py',1,9,'{}'),
('badmeta',2,'Function','one','badmeta.one','a.py',11,19,'{}'),
('badmeta',3,'Function','two','badmeta.two','a.py',21,29,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('badmeta',1,2,'CALLS','{}'),('badmeta',1,3,'CALLS','{}');
-- graph: big
-- 5,100 callees of one function pass the row ceiling. 80 functions that all
-- call each other pass the edge ceiling. One contract has 5,050 overrides.
CREATE TABLE IF NOT EXISTS store_meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);
INSERT OR REPLACE INTO store_meta VALUES ('db_uid','fedcba9876543210'),('mutation_gen','1');
INSERT INTO projects VALUES ('big','2026-12-23T00:00:00Z','/srv/big');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('big',1,'Function','hub','big.hub','hub.go',1,9,'{}'),
('big',2,'Function','callit','big.callit','hub.go',11,19,'{}'),
('big',3,'Method','iface','big.I.iface','hub.go',21,29,'{}');
WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<5099)
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties)
SELECT 'big',1000+i,'Method','f'||i,'big.p'||(i%7)||'.f'||i,'p'||(i%7)||'.go',i,i+5,'{}' FROM n;
WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<79)
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties)
SELECT 'big',100+i,'Function','c'||i,'big.clique.c'||i,'clique.go',i,i+5,'{}' FROM n;
INSERT INTO edges(project,source_id,target_id,type,properties)
SELECT 'big',1,id,'CALLS','{"args":['||id||'],"strategy":"lsp_x","confidence":0.75}' FROM nodes WHERE id>=1000;
INSERT INTO edges(project,source_id,target_id,type,properties)
SELECT 'big',a.id,b.id,'CALLS','{"strategy":"lsp_x","confidence":0.75}' FROM nodes a, nodes b
WHERE a.id BETWEEN 100 AND 179 AND b.id BETWEEN 100 AND 179 AND a.id<>b.id;
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES ('big',2,3,'CALLS','{"callee":"x.iface"}');
INSERT INTO edges(project,source_id,target_id,type,properties)
SELECT 'big',id,3,'OVERRIDE','{}' FROM nodes WHERE id BETWEEN 1000 AND 6049;
-- graph: snips
CREATE TABLE IF NOT EXISTS store_meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);
INSERT OR REPLACE INTO store_meta VALUES ('db_uid','00112233aabbccdd'),('mutation_gen','42');
CREATE TABLE IF NOT EXISTS doc_link_candidates(project TEXT NOT NULL, section_qn TEXT NOT NULL, target_qn TEXT NOT NULL, rank INTEGER NOT NULL, score REAL NOT NULL, p REAL NOT NULL, evidence TEXT NOT NULL DEFAULT '');
INSERT INTO projects VALUES ('snips','2026-12-23T00:00:00Z','sources');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('snips',1,'Function','alpha','snips.app.alpha','src/app.py',2,4,'{}'),
('snips',2,'Function','beta','snips.app.beta','src/app.py',6,9,'{}'),
('snips',3,'File','app.py','snips.app.__file__','src/app.py',0,0,'{}'),
('snips',4,'Function','crlf','snips.crlf.crlf','src/crlf.c',1,3,'{}'),
('snips',5,'Function','drift','snips.drift.drift','src/drift.py',1,2,'{}'),
('snips',6,'Function','loose','snips.loose.loose','src/loose.py',2,3,'{}'),
('snips',7,'Function','missing','snips.missing.missing','src/missing.py',1,2,'{}'),
('snips',8,'Class','Big','snips.big.Big','src/big.py',1,650,'{}'),
('snips',9,'Method','one','snips.big.Big.one','src/big.py',2,5,'{}'),
('snips',10,'Method','two','snips.big.Big.two','src/big.py',7,600,'{}'),
('snips',11,'Method','three','snips.big.Big.three','src/big.py',7,600,'{}'),
('snips',12,'Class','After','snips.big.After','src/big.py',651,660,'{}'),
('snips',13,'Section','Page 1','snips.doc.page1','doc/manual.PDF',1,1,'{"docstring":"First page\nof the manual"}'),
('snips',14,'Section','Page 2','snips.doc.page2','doc/manual.PDF',2,2,'{"docstring":""}'),
('snips',15,'Section','Page 3','snips.doc.page3','doc/manual.PDF',3,3,'{"docstring":'),
('snips',16,'Function','nul','snips.nul.nul','src/nul.py',1,3,'{}'),
('snips',17,'Function','outside','snips.outside.outside','../outside.py',1,2,'{}'),
('snips',18,'Function','long','snips.long.long','src/long.py',1,3,'{}'),
('snips',19,'Section','Usage','snips.readme.Usage','README.md',1,3,'{}'),
('snips',20,'Function','dup','snips.a.dup','src/app.py',2,4,'{}'),
('snips',21,'Function','dup','snips.b.dup','src/app.py',6,9,'{}'),
('snips',22,'Function','stubbed','snips.c.stubbed','src/app.py',2,2,'{}'),
('snips',23,'Function','stubbed','snips.d.stubbed','src/app.py',6,9,'{}'),
('snips',24,'Method','send','snips.S.send(int)','src/app.py',2,4,'{}'),
('snips',25,'Method','send','snips.S.send(String)','src/app.py',6,6,'{}'),
('snips',26,'Method','close','snips.S.close(_:Data)','src/app.py',6,9,'{}'),
('snips',27,'Macro','LIMIT','snips.w.LIMIT#macro','src/app.py',2,2,'{}'),
('snips',28,'Function','noend','snips.app.noend','src/app.py',5,0,'{}'),
('snips',29,'Function','nofile','snips.app.nofile','',1,2,'{}'),
('snips',30,'Function','@bytes:x','snips.odd.@bytes:x','src/app.py',2,4,'{}'),
('snips',31,'Function',CAST(X'62FF' AS TEXT),'snips.odd.bad','src/app.py',2,4,'{}'),
('snips',32,'Function','dirty','snips.dirty.dirty','src/dirty.py',1,2,'{}'),
('snips',33,'Function','clipped','snips.dirty.clipped','src/clipped.py',1,2,'{}'),
('snips',34,'Folder','src','snips.src','src',0,0,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('snips',2,1,'CALLS','{}'),('snips',10,1,'HTTP_CALLS','{}'),('snips',31,1,'CALLS','{}'),
('snips',1,4,'CALLS','{}'),('snips',1,30,'ASYNC_CALLS','{}'),('snips',1,5,'USAGE','{}');
INSERT INTO index_coverage VALUES
('snips','src/app.py','parse_partial','3-4,8-9'),
('snips','src/crlf.c','parse_partial',''),
('snips','src/dirty.py','parse_unusable',''),
('snips','src/loose.py','read','x'),
('snips','src/clipped.py','parse_partial',replace(hex(zeroblob(260)),'00','12-é,'));
INSERT INTO doc_link_candidates VALUES
('snips','snips.readme.Usage','snips.app.alpha',1,2.5,0.91249,'{"kind":"terms","shared_terms":3,"name_tokens":2}'),
('snips','snips.readme.Usage','snips.app.beta',2,1.5,0.5,'{"kind":7,"position":"heading","shared_terms":1.5}'),
('snips','snips.readme.Usage','snips.gone',3,1.0,0.4,'{}'),
('snips','snips.readme.Usage','snips.src',4,0.5,0.1,'broken'),
('snips','snips.readme.Usage','snips.app.__file__',1,0.5,0.3,'{"shared_terms":4294967298,"name_tokens":-3}'),
('snips','snips.doc.page1','snips.app.alpha',1,0.5,0.25,'{"position":"body"}');
-- graph: rootless
INSERT INTO projects VALUES ('rootless','2026-12-23T00:00:00Z','');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('rootless',1,'Function','f','rootless.f','nowhere/f.py',1,2,'{}');
