-- Graphs that detect_changes_recorded_test.rs serves. The rows of app name the
-- functions in the files that the test writes. The other graphs are for default
-- bases, unusual entries, sizes and damaged metadata.
-- graph: app
INSERT INTO projects VALUES ('app','2026-12-22T16:13:52Z','@ROOT@/app');
DROP TABLE IF EXISTS store_meta;
CREATE TABLE store_meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);
INSERT INTO store_meta VALUES ('db_uid','0123456789abcdef'),('mutation_gen','7');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('app',1,'Project','app','app','',0,0,'{}'),
('app',2,'File','main.go','app.api.main.go.__file__','api/main.go',0,0,'{}'),
('app',3,'Function','main','app.api.main.main','api/main.go',3,5,'{}'),
('app',4,'Function','helper','app.api.main.helper','api/main.go',7,9,'{}'),
('app',5,'Function','Load','app.api.store.Load','api/store.go',3,5,'{}'),
('app',6,'Function','Save','app.api.store.Save','api/store.go',7,9,'{}'),
('app',7,'Function','Close','app.api.store.Close','api/store.go',11,13,'{}'),
('app',8,'Function','Legacy','app.api.new_name.Legacy','api/new_name.go',3,5,'{}'),
('app',9,'Function','Removed','app.api.removed.Removed','api/removed.go',3,5,'{}'),
('app',10,'Function','größe','app.tools.größe.größe','tools/größe.py',1,2,'{}'),
('app',11,'Function','render','app.tools.report.render','tools/report.py',1,2,'{}'),
('app',12,'Function','totals','app.tools.report.totals','tools/report.py',4,5,'{}'),
('app',13,'Function','test_render','app.tests.report_test.test_render','tests/report_test.py',1,2,'{"is_test":true}'),
('app',14,'Function','util','app.new.deep.util.util','new/deep/util.py',1,2,'{}'),
('app',15,'Function','broken','app.new.line
break.broken','new/line
break.py',1,2,'{}'),
('app',16,'Section','Notes','app.docs.with space.Notes','docs/with space.md',1,3,'{}'),
('app',17,'Function','odd','@bytes:odd','@bytes:odd.txt',1,1,'{}'),
('app',18,'Function','odd','@utf8:odd "x", y','@utf8:odd.txt',1,1,'{}'),
('app',19,'Module','report','app.tools.report','tools/report.py',1,5,'{}'),
('app',20,'Function','case_int','app.new.deep.util.case_int','new/deep/util.py',1,1,'{"is_test":1}'),
('app',21,'Function','case_role','app.new.deep.util.case_role','new/deep/util.py',2,2,'{"test_role":"helper"}'),
('app',22,'Function','not_test','app.new.deep.util.not_test','new/deep/util.py',2,2,'{"is_test":0,"test_role":"other"}'),
('app',23,'Function','bad_props','app.new.deep.util.bad_props','new/deep/util.py',1,2,'{'),
('app',31,'Function','step1','app.chain.level1.step.step1','chain/level1/step.go',3,5,'{}'),
('app',32,'Function','step2','app.chain.level2.step.step2','chain/level2/step.go',3,5,'{}'),
('app',33,'Function','step3','app.chain.level3.step.step3','chain/level3/step.go',3,5,'{}'),
('app',34,'Function','step4','app.chain.level4.step.step4','chain/level4/step.go',3,5,'{}'),
('app',35,'Function','step5','app.chain.level5.step.step5','chain/level5/step.go',3,5,'{}'),
('app',36,'Function','step6','app.chain.level6.step.step6','chain/level6/step.go',3,5,'{}'),
('app',37,'Function','step7','app.chain.level7.step.step7','chain/level7/step.go',3,5,'{}'),
('app',38,'Function','step8','app.chain.level8.step.step8','chain/level8/step.go',3,5,'{}'),
('app',39,'Function','step9','app.chain.level9.step.step9','chain/level9/step.go',3,5,'{}'),
('app',40,'Function','step10','app.chain.level10.step.step10','chain/level10/step.go',3,5,'{}'),
('app',41,'Function','step11','app.chain.level11.step.step11','chain/level11/step.go',3,5,'{}'),
('app',42,'Function','step12','app.chain.level12.step.step12','chain/level12/step.go',3,5,'{}'),
('app',43,'Function','step13','app.chain.level13.step.step13','chain/level13/step.go',3,5,'{}'),
('app',44,'Function','step14','app.chain.level14.step.step14','chain/level14/step.go',3,5,'{}'),
('app',45,'Function','step15','app.chain.level15.step.step15','chain/level15/step.go',3,5,'{}'),
('app',46,'Function','step16','app.chain.level16.step.step16','chain/level16/step.go',3,5,'{}'),
('app',47,'Function','step17','app.chain.level17.step.step17','chain/level17/step.go',3,5,'{}'),
('app',48,'Function','step18','app.chain.level18.step.step18','chain/level18/step.go',3,5,'{}'),
('app',60,'Function','rootless','app.rootless','',1,2,'{}'),
('app',61,'Function','plain','app.plain','plain.go',1,2,'{}'),
('app',62,'Function','far','remote.far','.a/b/c/d.go',1,2,'{}');
INSERT INTO edges(project,source_id,target_id,type) VALUES
('app',3,5,'CALLS'),
('app',4,6,'CALLS'),
('app',3,4,'CALLS'),
('app',8,7,'CALLS'),
('app',9,7,'CALLS'),
('app',11,12,'CALLS'),
('app',13,11,'CALLS'),
('app',12,10,'CALLS'),
('app',14,10,'CALLS'),
('app',10,61,'CALLS'),
('app',60,5,'CALLS'),
('app',61,5,'CALLS'),
('app',62,3,'CALLS'),
('app',18,17,'CALLS'),
('app',17,14,'CALLS'),
('app',15,14,'USAGE'),
('app',16,11,'DOCUMENTS'),
('app',4,12,'USAGE'),
('app',14,13,'TESTS'),
('app',31,3,'CALLS'),
('app',32,31,'CALLS'),
('app',33,32,'CALLS'),
('app',34,33,'CALLS'),
('app',35,34,'CALLS'),
('app',36,35,'CALLS'),
('app',37,36,'CALLS'),
('app',38,37,'CALLS'),
('app',39,38,'CALLS'),
('app',40,39,'CALLS'),
('app',41,40,'CALLS'),
('app',42,41,'CALLS'),
('app',43,42,'CALLS'),
('app',44,43,'CALLS'),
('app',45,44,'CALLS'),
('app',46,45,'CALLS'),
('app',47,46,'CALLS'),
('app',48,47,'CALLS'),
('app',33,31,'USAGE');
-- graph: tools
INSERT INTO projects VALUES ('tools','2026-12-22T16:13:52Z','@ROOT@/app/tools');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('tools',1,'Function','größe','tools.größe.größe','größe.py',1,2,'{}'),
('tools',2,'Function','render','tools.report.render','report.py',1,2,'{}'),
('tools',3,'Function','totals','tools.report.totals','report.py',4,5,'{}');
INSERT INTO edges(project,source_id,target_id,type) VALUES
('tools',2,3,'CALLS'),
('tools',3,1,'CALLS');
-- graph: clean
INSERT INTO projects VALUES ('clean','2026-12-22T16:13:52Z','@ROOT@/clean');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('clean',1,'Function','a','clean.a.a','a.py',1,2,'{}'),
('clean',2,'Function','b','clean.b.b','b.py',1,2,'{}');
INSERT INTO edges(project,source_id,target_id,type) VALUES
('clean',2,1,'CALLS');
-- graph: trunk
INSERT INTO projects VALUES ('trunk','2026-12-22T16:13:52Z','@ROOT@/trunk');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('trunk',1,'Function','a','trunk.a.a','a.py',1,2,'{}'),
('trunk',2,'Function','b','trunk.b.b','b.py',1,2,'{}');
INSERT INTO edges(project,source_id,target_id,type) VALUES
('trunk',2,1,'CALLS');
-- graph: odd_ref
INSERT INTO projects VALUES ('odd_ref','2026-12-22T16:13:52Z','@ROOT@/odd_ref');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('odd_ref',1,'Function','a','odd_ref.a.a','a.py',1,2,'{}'),
('odd_ref',2,'Function','b','odd_ref.b.b','b.py',1,2,'{}');
INSERT INTO edges(project,source_id,target_id,type) VALUES
('odd_ref',2,1,'CALLS');
-- graph: master
INSERT INTO projects VALUES ('master','2026-12-22T16:13:52Z','@ROOT@/master');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('master',1,'Function','a','master.a.a','a.py',1,2,'{}'),
('master',2,'Function','b','master.b.b','b.py',1,2,'{}');
INSERT INTO edges(project,source_id,target_id,type) VALUES
('master',2,1,'CALLS');
-- graph: upstream
INSERT INTO projects VALUES ('upstream','2026-12-22T16:13:52Z','@ROOT@/upstream');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('upstream',1,'Function','a','upstream.a.a','a.py',1,2,'{}'),
('upstream',2,'Function','b','upstream.b.b','b.py',1,2,'{}');
INSERT INTO edges(project,source_id,target_id,type) VALUES
('upstream',2,1,'CALLS');
-- graph: no_base
INSERT INTO projects VALUES ('no_base','2026-12-22T16:13:52Z','@ROOT@/no_base');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('no_base',1,'Function','a','no_base.a.a','a.py',1,2,'{}'),
('no_base',2,'Function','b','no_base.b.b','b.py',1,2,'{}');
INSERT INTO edges(project,source_id,target_id,type) VALUES
('no_base',2,1,'CALLS');
-- graph: orphan
INSERT INTO projects VALUES ('orphan','2026-12-22T16:13:52Z','@ROOT@/orphan');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('orphan',1,'Function','a','orphan.a.a','a.py',1,2,'{}'),
('orphan',2,'Function','b','orphan.b.b','b.py',1,2,'{}');
INSERT INTO edges(project,source_id,target_id,type) VALUES
('orphan',2,1,'CALLS');
-- graph: unborn
INSERT INTO projects VALUES ('unborn','2026-12-22T16:13:52Z','@ROOT@/unborn');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('unborn',1,'Function','a','unborn.a.a','a.py',1,2,'{}'),
('unborn',2,'Function','b','unborn.b.b','b.py',1,2,'{}');
INSERT INTO edges(project,source_id,target_id,type) VALUES
('unborn',2,1,'CALLS');
-- graph: links
INSERT INTO projects VALUES ('links','2026-12-22T16:13:52Z','@ROOT@/links');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('links',1,'Function','a','links.a.a','a.py',1,2,'{}'),
('links',2,'Function','b','links.b.b','b.py',1,2,'{}');
INSERT INTO edges(project,source_id,target_id,type) VALUES
('links',2,1,'CALLS');
-- graph: nested
INSERT INTO projects VALUES ('nested','2026-12-22T16:13:52Z','@ROOT@/nested');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('nested',1,'Function','a','nested.a.a','a.py',1,2,'{}'),
('nested',2,'Function','b','nested.b.b','b.py',1,2,'{}');
INSERT INTO edges(project,source_id,target_id,type) VALUES
('nested',2,1,'CALLS');
-- graph: bad_config
INSERT INTO projects VALUES ('bad_config','2026-12-22T16:13:52Z','@ROOT@/bad_config');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('bad_config',1,'Function','a','bad_config.a.a','a.py',1,2,'{}'),
('bad_config',2,'Function','b','bad_config.b.b','b.py',1,2,'{}');
INSERT INTO edges(project,source_id,target_id,type) VALUES
('bad_config',2,1,'CALLS');
-- graph: plain
INSERT INTO projects VALUES ('plain','2026-12-22T16:13:52Z','@ROOT@/plain');
-- graph: gone
INSERT INTO projects VALUES ('gone','2026-12-22T16:13:52Z','@ROOT@/gone');
-- graph: long
INSERT INTO projects VALUES ('long','2026-12-22T16:13:52Z','@LONG@');
-- graph: quoted
INSERT INTO projects VALUES ('quoted','2026-12-22T16:13:52Z','@ROOT@/it''s');
-- graph: amp
INSERT INTO projects VALUES ('amp','2026-12-22T16:13:52Z','@ROOT@/a & b');
-- graph: backslash
INSERT INTO projects VALUES ('backslash','2026-12-22T16:13:52Z','@ROOT@/a\b');
-- graph: dollar
INSERT INTO projects VALUES ('dollar','2026-12-22T16:13:52Z','@ROOT@/$HOME');
-- graph: rootless
INSERT INTO projects VALUES ('rootless','2026-12-22T16:13:52Z','');
-- graph: bad_generation
INSERT INTO projects VALUES ('bad_generation','2026-12-22T16:13:52Z','@ROOT@/clean');
DROP TABLE IF EXISTS store_meta;
CREATE TABLE store_meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);
INSERT INTO store_meta VALUES ('db_uid','0123456789abcdef'),('mutation_gen','x');
-- graph: no_edges
INSERT INTO projects VALUES ('no_edges','2026-12-22T16:13:52Z','@ROOT@/links');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line) VALUES ('no_edges',1,'Function','a','a.a','a.py',1,2);
DROP TABLE edges;
-- graph: no_nodes
INSERT INTO projects VALUES ('no_nodes','2026-12-22T16:13:52Z','@ROOT@/links');
DROP TABLE nodes;
-- graph: hunks
INSERT INTO projects VALUES ('hunks','2026-12-22T16:13:52Z','@ROOT@/hunks');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('hunks',1,'Function','first','hunks.first','many.py',1,2,'{}'),
('hunks',2,'Function','past','hunks.past','many.py',9100,9200,'{}'),
('hunks',3,'Function','user','hunks.user','use.py',1,2,'{}');
INSERT INTO edges(project,source_id,target_id,type) VALUES
('hunks',3,2,'CALLS');
-- graph: bulk
INSERT INTO projects VALUES ('bulk','2026-12-22T16:13:52Z','@ROOT@/bulk');
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<40)
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line)
SELECT 'bulk',i,'Function','f'||i,'bulk.src.components.changed.f'||i,printf('src/components/changed/f%02d.c',i),1,3 FROM n;
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<900)
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line)
SELECT 'bulk',1000+i,'Function','caller'||i,printf('bulk.packages.part%03d.caller%04d',i%300,i),printf('packages/part%03d/sub/c%d.c',i%300,i),1,3 FROM n;
INSERT INTO edges(project,source_id,target_id,type)
SELECT 'bulk',id,1+id%40,'CALLS' FROM nodes WHERE id>1000;
-- graph: saturated
INSERT INTO projects VALUES ('saturated','2026-12-22T16:13:52Z','@ROOT@/bulk');
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<40)
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line)
SELECT 'saturated',i,'Function','f'||i,'saturated.src.components.changed.f'||i,printf('src/components/changed/f%02d.c',i),1,3 FROM n;
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<5100)
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line)
SELECT 'saturated',1000+i,'Function','caller'||i,printf('saturated.packages.part%03d.caller%04d',i%300,i),printf('packages/part%03d/sub/c%d.c',i%300,i),1,3 FROM n;
INSERT INTO edges(project,source_id,target_id,type)
SELECT 'saturated',id,1+id%40,'CALLS' FROM nodes WHERE id>1000;
