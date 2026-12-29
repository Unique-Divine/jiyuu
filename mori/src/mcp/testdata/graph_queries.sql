-- Graphs that graph_queries_recorded_test.rs serves.
-- graph: shop
INSERT INTO projects VALUES ('shop','2026-12-22T00:00:00Z','/srv/shop');
CREATE TABLE store_meta(k TEXT PRIMARY KEY, v TEXT);
INSERT INTO store_meta VALUES ('db_uid','0123456789abcdef'),('mutation_gen','7');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('shop',1,'Project','shop','shop','',0,0,'{}'),
('shop',2,'File','orders.go','shop.api.orders.go.__file__','api/orders.go',0,0,'{}'),
('shop',3,'Module','orders','shop.api.orders','api/orders.go',1,90,'{}'),
('shop',4,'Function','CreateOrder','shop.api.orders.CreateOrder','api/orders.go',10,20,'{"signature":"(w http.ResponseWriter, r *http.Request)","is_entry_point":true,"complexity":3,"fp":"00ff","sp":"1,2","bt":"order create"}'),
('shop',5,'Function','ListOrders','shop.api.orders.ListOrders','api/orders.go',22,30,'{"signature":"()","complexity":1.50,"tags":["a", {"b" : 1e2, "c":[]}],"exported":true,"doc":null}'),
('shop',6,'Function','saveOrder','shop.api.store.saveOrder','api/store.go',5,5,'{"signature":"","complexity":4294967301,"exported":false}'),
('shop',7,'Method','Total','shop.api.orders.Order.Total','api/orders.go',40,38,'{"signature":"() int","complexity":-0,"importance":1.4142135623730951}'),
('shop',8,'Class','Order','shop.api.orders.Order','api/orders.go',32,60,'{"fields":{"@utf8:k":"@bytes:v","n":"line\nbreak\u0001"},"big":18446744073709551615,"huge":18446744073709551616}'),
('shop',9,'Class','OrderView','shop.web.view.OrderView','web/view.ts',1,80,'not json'),
('shop',10,'Method','render','shop.web.view.OrderView.render','web/view.ts',4,9,'["an","array"]'),
('shop',11,'Method','render','shop.web.view.OrderView.render(int)','web/view.ts',11,14,'{"signature":"(int)","signature":"twice"}'),
('shop',12,'Route','/orders','__route__GET__/orders','',0,0,'{"method":"GET"}'),
('shop',13,'Variable','orders','shop.api.store.orders','api/store.go',2,2,'{}'),
('shop',14,'Resource','order-api','shop.deploy.order-api','deploy/api.yaml',1,30,'{"kind":"Deployment","obj_key":"apps/Deployment/prod/order-api"}'),
('shop',15,'Resource','order-db','shop.deploy.order-db','deploy/db.yaml',1,12,'{"kind":"Service","obj_key":"v1/Service/stage_1/order-db"}'),
('shop',16,'Function','main','main','main.go',1,3,'{"is_entry_point":true}'),
('shop',17,'Function','helper','helper','main.go',5,6,'{"small":1.5e-7,"tiny":0.000012,"wide":1e20,"over":1e21,"zero":-0.0}'),
('shop',18,'Function','order_report','shop.tools.report.order_report','tools/report.py',1,4,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('shop',2,3,'DEFINES','{}'),('shop',2,4,'DEFINES','{}'),('shop',2,5,'DEFINES','{}'),
('shop',4,6,'CALLS','{"args":["row"],"fp":"kept"}'),('shop',5,6,'CALLS','{}'),
('shop',5,7,'CALLS','{}'),('shop',10,5,'HTTP_CALLS','{"url":"/orders"}'),
('shop',16,4,'CALLS','{}'),('shop',16,17,'CALLS','{}'),('shop',4,12,'HANDLES','{}'),
('shop',8,7,'DEFINES_METHOD','{}'),('shop',18,18,'CALLS','{}');
INSERT INTO nodes_fts(rowid,name,qualified_name,label,file_path,body) SELECT id,
 CASE name WHEN 'CreateOrder' THEN 'Create Order' WHEN 'ListOrders' THEN 'List Orders' WHEN 'saveOrder' THEN 'save Order' WHEN 'OrderView' THEN 'Order View' WHEN 'order_report' THEN 'order report' ELSE name END,
 qualified_name,label,file_path,'docs for '||name FROM nodes;
CREATE TABLE node_vectors(node_id INTEGER PRIMARY KEY, project TEXT NOT NULL, vector BLOB NOT NULL);
CREATE TABLE token_vectors(id INTEGER PRIMARY KEY, project TEXT NOT NULL, token TEXT NOT NULL, vector BLOB NOT NULL, idf INTEGER NOT NULL);
INSERT INTO token_vectors VALUES
(1,'shop','order',CAST(CAST(X'7F' AS TEXT)||CAST(zeroblob(767) AS TEXT) AS BLOB),1),
(2,'shop','view',CAST(CAST(X'007F' AS TEXT)||CAST(zeroblob(766) AS TEXT) AS BLOB),1);
INSERT INTO node_vectors SELECT id,'shop',CAST(CAST(X'7F' AS TEXT)||char(id*5)||CAST(zeroblob(766) AS TEXT) AS BLOB) FROM nodes;
-- The miss graph that graph="missed" reads.
INSERT INTO projects VALUES ('shop::missed','2026-12-22T00:00:00Z','/srv/shop');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path) VALUES ('shop::missed',90,'File','broken.go','shop::missed.broken.go','api/broken.go');
-- graph: odd
-- Reserved prefixes, invalid UTF-8, control bytes, text that looks like a
-- literal, and no generation.
INSERT INTO projects VALUES ('odd','2026-12-22T00:00:00Z','/srv/odd');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('odd',1,'Function','a','@bytes:00ff','src/a.go',1,2,'{"note":"@utf8:x","deep":{"k":"@bytes:y"}}'),
('odd',2,'Function','b',CAST(X'6261645FE282FF5F' AS TEXT),CAST(X'7372632FC3282E676F' AS TEXT),1,1,CAST(X'7B226E6F7465223A22FF227D' AS TEXT)),
('odd',3,'Function','c','tab	and "quote" \ slash','src\win\c.go',3,0,'{"note":"\ud800"}'),
('odd',4,'Function','d','line'||char(10)||'bell'||char(7)||'us'||char(31)||'del'||char(127),'true',0,9,'{"note":"\u0000cut"}'),
('odd',5,'@utf8:Label','e','12.5','-',-1,4,'{"note":{"nul":"a\u0000b"}}'),
('odd',6,'Method','f','größe.日本','lib/größe.go',7,8,'{"note":"größe"}'),
('odd',7,'Class','.g','.g','lib/g.go',1,1,'{}'),
('odd',8,'Class','','odd.trailing.','',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('odd',1,2,'CALLS','{}'),('odd',2,3,'CALLS','{}'),('odd',4,1,'CALLS','{}'),('odd',1,4,'@utf8:EDGE','{}');
INSERT INTO nodes_fts(rowid,name,qualified_name,label,file_path,body) SELECT id,'needle',qualified_name,label,file_path,'' FROM nodes;
-- graph: long
-- 60 rows whose names have about 900 bytes, for the output budgets.
INSERT INTO projects VALUES ('long','2026-12-22T00:00:00Z','/srv/long');
CREATE TABLE store_meta(k TEXT PRIMARY KEY, v TEXT);
INSERT INTO store_meta VALUES ('db_uid','fedcba9876543210'),('mutation_gen','12');
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<60)
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) SELECT 'long',i,'Function','f'||i,printf('long.pkg%d.%s.f%d',i%3,substr(replace(hex(zeroblob(450)),'0','q'),1,880),i),printf('src/packages/pkg%d/file%d.go',i%3,i/4),i,i+3,printf('{"signature":"(%s)","rank":%d}',substr(replace(hex(zeroblob(60)),'0','s'),1,i),i) FROM n;
INSERT INTO edges(project,source_id,target_id,type) SELECT 'long',id,id+1,'CALLS' FROM nodes WHERE id<60;
INSERT INTO nodes_fts(rowid,name,qualified_name,label,file_path,body) SELECT id,'needle '||name,qualified_name,label,file_path,'' FROM nodes;
CREATE TABLE node_vectors(node_id INTEGER PRIMARY KEY, project TEXT NOT NULL, vector BLOB NOT NULL);
INSERT INTO node_vectors SELECT id,'long',CAST(CAST(X'7F' AS TEXT)||char(id)||CAST(zeroblob(766) AS TEXT) AS BLOB) FROM nodes;
CREATE TABLE token_vectors(id INTEGER PRIMARY KEY, project TEXT NOT NULL, token TEXT NOT NULL, vector BLOB NOT NULL, idf INTEGER NOT NULL);
INSERT INTO token_vectors VALUES (1,'long','needle',CAST(CAST(X'7F' AS TEXT)||CAST(zeroblob(767) AS TEXT) AS BLOB),1);
-- graph: many
-- More matches than the ranked window of 2000 holds.
INSERT INTO projects VALUES ('many','2026-12-22T00:00:00Z','/srv/many');
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<2100)
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) SELECT 'many',i,CASE WHEN i%700=0 THEN 'Class' ELSE 'Function' END,'needle'||i,printf('many.pkg.needle%04d',i),printf('src/file%d.go',i%5),i,i,'{}' FROM n;
INSERT INTO nodes_fts(rowid,name,qualified_name,label,file_path,body) SELECT id,'needle',qualified_name,label,file_path,'' FROM nodes;
-- graph: lean
-- No full-text table, a malformed vector table and a malformed generation.
INSERT INTO projects VALUES ('lean','2026-12-22T00:00:00Z','/srv/lean');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path) VALUES ('lean',1,'Function','needle','lean.needle','a.go');
DROP TABLE nodes_fts;
CREATE TABLE node_vectors(node_id INTEGER PRIMARY KEY, project TEXT);
CREATE TABLE store_meta(k TEXT PRIMARY KEY, v TEXT);
INSERT INTO store_meta VALUES ('db_uid','SHORT'),('mutation_gen','7');
-- graph: bare
INSERT INTO projects VALUES ('bare','2026-12-22T00:00:00Z','/srv/bare');
