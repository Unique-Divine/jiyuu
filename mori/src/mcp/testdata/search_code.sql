-- Graphs that search_code_recorded_test.rs serves. @ROOT@ is the directory
-- that holds the source trees which the test writes.
-- graph: app
INSERT INTO projects VALUES ('app','2026-12-23T00:00:00Z','@ROOT@/app');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line) VALUES
('app',1,'File','main.go','app.api.main.go.__file__','api/main.go',0,0),
('app',2,'File','orders.go','app.api.handlers.orders.go.__file__','api/handlers/orders.go',0,0),
('app',3,'File','größe.py','app.tools.größe.py.__file__','tools/größe.py',0,0),
('app',4,'File','notes.md','app.docs.with space.notes.md.__file__','docs/with space/notes.md',0,0),
('app',5,'File','lib.go','app.vendor.lib.go.__file__','vendor/lib.go',0,0),
('app',6,'File','orders_test.go','app.api.handlers.orders_test.go.__file__','api/handlers/orders_test.go',0,0),
('app',7,'File','raw.txt','app.raw.txt.__file__','raw.txt',0,0),
('app',8,'File','binary.dat','app.binary.dat.__file__','binary.dat',0,0),
('app',9,'File','late_nul.txt','app.late_nul.txt.__file__','late_nul.txt',0,0),
('app',10,'File','crlf.txt','app.crlf.txt.__file__','crlf.txt',0,0),
('app',11,'File','long.txt','app.long.txt.__file__','long.txt',0,0),
('app',12,'File','bytes.txt','app.bytes.txt.__file__','bytes.txt',0,0),
('app',13,'File','a:b.txt','app.a:b.txt.__file__','a:b.txt',0,0),
('app',14,'File','link.txt','app.link.txt.__file__','link.txt',0,0),
('app',15,'File','secret.txt','app.outside.secret.txt.__file__','outside/secret.txt',0,0),
('app',16,'File','missing.go','app.missing.go.__file__','missing.go',0,0),
('app',17,'File','api','app.api.__file__','api',0,0),
('app',18,'File','empty.txt','app.empty.txt.__file__','empty.txt',0,0),
('app',19,'File','split','app.split.__file__','split'||char(10)||'raw.txt',0,0),
('app',20,'File','many.py','app.many.py.__file__','many.py',0,0),
('app',21,'File','up.txt','app.up.txt.__file__','../secret/secret.txt',0,0),
('app',22,'Folder','api','app.api','api',0,0),
('app',30,'Module','api/main.go','app.api.main','api/main.go',1,12),
('app',31,'Function','main','app.api.main.main','api/main.go',3,6),
('app',32,'Function','helper','app.api.main.helper','api/main.go',8,12),
('app',33,'Class','Orders','app.api.handlers.Orders','api/handlers/orders.go',1,30),
('app',34,'Method','List','app.api.handlers.Orders.List','api/handlers/orders.go',4,9),
('app',35,'Method','Alias','app.api.handlers.Orders.Alias','api/handlers/orders.go',4,9),
('app',36,'Route','/orders','__route__GET__/orders','api/handlers/orders.go',11,11),
('app',37,'Function','größe','app.tools.größe.größe','tools/größe.py',1,2),
('app',38,'Section','Needle notes','app.docs.notes','docs/with space/notes.md',1,4),
('app',39,'Function','Vendored','app.vendor.Vendored','vendor/lib.go',1,3),
('app',40,'Function','TestList','app.api.handlers.TestList','api/handlers/orders_test.go',1,3),
('app',41,'A label of more than sixty-three bytes, which the reply has to cut short','many','@bytes:many','many.py',1,900),
('app',42,'Function','secret','app.outside.secret','outside/secret.txt',1,3),
('app',43,'Function','reversed','app.raw.reversed','raw.txt',9,2);
INSERT INTO edges(project,source_id,target_id,type) VALUES
('app',31,32,'CALLS'),('app',31,34,'CALLS'),('app',40,34,'CALLS'),
('app',32,39,'CALLS'),('app',34,39,'CALLS'),('app',37,39,'CALLS'),
('app',40,37,'USAGE'),('app',32,32,'CALLS');
-- graph: plain
-- No nodes, so the scan walks the directory.
INSERT INTO projects VALUES ('plain','2026-12-23T00:00:00Z','@ROOT@/app');
-- graph: legacy
-- No File nodes: every node path is a scan operand.
INSERT INTO projects VALUES ('legacy','2026-12-23T00:00:00Z','@ROOT@/app/');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line) VALUES
('legacy',1,'Folder','api','legacy.api','api',0,0),
('legacy',2,'Function','main','legacy.api.main','api/main.go',3,6),
('legacy',3,'Function','len','builtins.len','<python-builtins>',1,1);
-- graph: gone
INSERT INTO projects VALUES ('gone','2026-12-23T00:00:00Z','@ROOT@/gone');
-- graph: gone_indexed
INSERT INTO projects VALUES ('gone_indexed','2026-12-23T00:00:00Z','@ROOT@/gone');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path) VALUES ('gone_indexed',1,'File','a.go','gone_indexed.a','a.go');
-- graph: quoted
INSERT INTO projects VALUES ('quoted','2026-12-23T00:00:00Z','@ROOT@/it''s');
-- graph: bulk
-- Past 2047 results the C degree query reports zero calls. 2047 is the last
-- count that works.
INSERT INTO projects VALUES ('bulk','2026-12-23T00:00:00Z','@ROOT@/bulk');
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<2100)
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line) SELECT 'bulk',i,'Function','f'||i,printf('bulk.f%04d',i),CASE WHEN i<=2047 THEN 'most.txt' ELSE 'rest.txt' END,CASE WHEN i<=2047 THEN i ELSE i-2047 END,CASE WHEN i<=2047 THEN i ELSE i-2047 END FROM n;
INSERT INTO edges(project,source_id,target_id,type) SELECT 'bulk',id,1+id%9,'CALLS' FROM nodes;
