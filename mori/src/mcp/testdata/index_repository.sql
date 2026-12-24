-- Graphs that index_repository_recorded_test.rs serves beside the ones that
-- its calls index: two owners of one root, one renamed owner, and a caller and
-- a handler for cross-repo mode.
-- graph: old-name
INSERT INTO projects VALUES ('old-name','2026-12-22T16:13:52Z','@ROOT@/shared');
-- graph: first
INSERT INTO projects VALUES ('first','2026-12-22T16:13:52Z','@ROOT@/twice');
-- graph: second
INSERT INTO projects VALUES ('second','2026-12-22T16:13:52Z','@ROOT@/twice');
-- graph: client
INSERT INTO projects VALUES ('client','2026-12-22T16:13:52Z','@ROOT@/services');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('client',1,'Function','call_once','client.call_once','client.c',1,2,'{}'),
('client',2,'Route','GET /orders','__route__GET__/orders','client.c',3,3,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('client',1,2,'HTTP_CALLS','{"url_path":"/orders","method":"GET"}');
-- graph: server
INSERT INTO projects VALUES ('server','2026-12-22T16:13:52Z','@ROOT@/services');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('server',1,'Route','GET /orders','__route__GET__/orders','server.c',3,3,'{}'),
('server',2,'Function','handle_once','server.handle_once','server.c',1,2,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('server',2,1,'HANDLES','{}');
-- graph: vanished
INSERT INTO projects VALUES ('vanished','2026-12-22T16:13:52Z','@ROOT@/vanished');
