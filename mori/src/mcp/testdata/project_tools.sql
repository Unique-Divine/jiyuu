-- Graphs that project_tools_recorded_test.rs serves. {DIR} is the test's
-- directory and {HEAD} the commit of the checkouts it makes there. The file
-- hashes belong to the files that the test writes.
-- graph: app
INSERT INTO projects(name,indexed_at,root_path) VALUES
('app','2026-12-22T16:13:52Z','{DIR}/clean');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('app','2026-12-22T16:13:52Z','full','2026-12-22T16:13:52Z','complete',1,7,5,1,1);
INSERT INTO index_checkout(project,indexed_checkout_sha) VALUES
('app','{HEAD}');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('app',1,'Function','main','app.main','src/same.rs',1,1,'{}'),
('app',2,'Function','run','app.run','src/same.rs',1,1,'{}'),
('app',3,'Function','größe','app.größe','src/same.rs',1,1,'{}'),
('app',4,'Function','@utf8:odd','app.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('app',1,2,'CALLS','{}'),
('app',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
INSERT INTO doc_link_unresolved(project,rel_path,line,syntax,raw,reason) VALUES
('app','src/same.rs',3,'backtick','Missing::thing','missing'),
('app','src/same.rs',9,'backtick','a\b​󠁁','missing'),
('app','src/größe.rs',2,'link',CAST(X'626164ffe282' AS TEXT),'ambiguous'),
('app','src/@',4,'@utf8:x','@bytes:00','external'),
('app','src/long.rs',5,'ssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssss','éééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééé','external'),
('app','src/edge.rs',6,'sssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssé','rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrr€tail','graph_gap'),
('app','',0,'','marker','unparseable');
INSERT INTO file_hashes(project,rel_path,sha256,mtime_ns,size) VALUES
('app','src/same.rs','b6a98d9ce9a2d9149288fa3df42d377c3e42737afdcdaf714e33c0a100b51060',1700000000000000000,6),
('app','src/edited.rs','5da8f23decf397b13f4f55b6fb8a61936238bfe08ed9d901132974f1beccc45c',1700000000000000000,6),
('app','src/touched.rs','b6a98d9ce9a2d9149288fa3df42d377c3e42737afdcdaf714e33c0a100b51060',1700000000000000000,6),
('app','src/both.rs','5da8f23decf397b13f4f55b6fb8a61936238bfe08ed9d901132974f1beccc45c',1700000000000000000,6),
('app','src/nohash.rs','',1700000000000000000,6),
('app','src/stale_nohash.rs','',1700000000000000000,6),
('app','src/badhash.rs','B6A98D9CE9A2D9149288FA3DF42D377C3E42737AFDCDAF714E33C0A100B51060',1700000000000000000,6),
('app','src/größe.rs','b6a98d9ce9a2d9149288fa3df42d377c3e42737afdcdaf714e33c0a100b51060',1700000000000000000,6),
('app','src/gone.rs','b6a98d9ce9a2d9149288fa3df42d377c3e42737afdcdaf714e33c0a100b51060',1700000000000000000,6),
('app','src/escape.rs','b6a98d9ce9a2d9149288fa3df42d377c3e42737afdcdaf714e33c0a100b51060',1700000000000000000,6),
('app','many','b6a98d9ce9a2d9149288fa3df42d377c3e42737afdcdaf714e33c0a100b51060',1700000000000000000,6);
INSERT INTO index_coverage(project,rel_path,kind,detail) VALUES
('app','src/r/plain.rs','parse_partial','3-4,9'),
('app','src/r/marker.rs','parse_partial','1-2,+5'),
('app','src/r/onlymarker.rs','parse_partial','+3'),
('app','src/r/reversed.rs','parse_partial','5-3'),
('app','src/r/words.rs','parse_partial','abc'),
('app','src/r/empty.rs','parse_partial',''),
('app','src/r/zero.rs','parse_partial','0-4'),
('app','src/r/open.rs','parse_partial','12-'),
('app','src/r/huge.rs','parse_partial','2147483648'),
('app','src/r/hugeend.rs','parse_partial','1-2147483648'),
('app','src/r/overflow.rs','parse_partial','99999999999999999999'),
('app','src/r/spaces.rs','parse_partial',' 3 - 4'),
('app','src/r/endspace.rs','parse_partial','3- 4,7'),
('app','src/r/sign.rs','parse_partial','3-+4'),
('app','src/r/minus.rs','parse_partial','3--4'),
('app','src/r/tail.rs','parse_partial','3-4 ,5  , 6'),
('app','src/r/junk.rs','parse_partial','3-4x,5'),
('app','src/r/commas.rs','parse_partial',',,1,,2'),
('app','src/r/tab.rs','parse_partial','3-	4'),
('app','src/r/max.rs','parse_partial','2147483647-2147483647'),
('app','src/r/many256.rs','parse_partial','1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98,99,100,101,102,103,104,105,106,107,108,109,110,111,112,113,114,115,116,117,118,119,120,121,122,123,124,125,126,127,128,129,130,131,132,133,134,135,136,137,138,139,140,141,142,143,144,145,146,147,148,149,150,151,152,153,154,155,156,157,158,159,160,161,162,163,164,165,166,167,168,169,170,171,172,173,174,175,176,177,178,179,180,181,182,183,184,185,186,187,188,189,190,191,192,193,194,195,196,197,198,199,200,201,202,203,204,205,206,207,208,209,210,211,212,213,214,215,216,217,218,219,220,221,222,223,224,225,226,227,228,229,230,231,232,233,234,235,236,237,238,239,240,241,242,243,244,245,246,247,248,249,250,251,252,253,254,255,256'),
('app','src/r/many257.rs','parse_partial','1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98,99,100,101,102,103,104,105,106,107,108,109,110,111,112,113,114,115,116,117,118,119,120,121,122,123,124,125,126,127,128,129,130,131,132,133,134,135,136,137,138,139,140,141,142,143,144,145,146,147,148,149,150,151,152,153,154,155,156,157,158,159,160,161,162,163,164,165,166,167,168,169,170,171,172,173,174,175,176,177,178,179,180,181,182,183,184,185,186,187,188,189,190,191,192,193,194,195,196,197,198,199,200,201,202,203,204,205,206,207,208,209,210,211,212,213,214,215,216,217,218,219,220,221,222,223,224,225,226,227,228,229,230,231,232,233,234,235,236,237,238,239,240,241,242,243,244,245,246,247,248,249,250,251,252,253,254,255,256,257'),
('app','src/both.rs','parse_partial','1-1'),
('app','src/both.rs','read','permission denied'),
('app','src/u/whole.rs','parse_unusable','1-200'),
('app','src/u/none.rs','parse_unusable','nothing'),
('app','src/u/neg.rs','parse_unusable','1- -5'),
('app','src/u/words.rs','parse_unusable','1-x'),
('app','src/u/plus.rs','parse_unusable','a-+12b'),
('app','src/calls.rs','unresolved_calls','[{"caller":"a"}]'),
('app','vendor','not_indexed_dir','.gitignore'),
('app','build out','not_indexed_dir',''),
('app','notes.bin','not_indexed_file','binary'),
('app','src/skipped.rs','oversized','too "big"
'),
('app','src/größe.rs','extract','@utf8:reason'),
('app','src/null.rs','read',NULL),
('app',CAST(X'7372632fff2e7273' AS TEXT),'read',CAST(X'fe' AS TEXT)),
('app','src/nokind.rs','','x');
-- graph: dirty
INSERT INTO projects(name,indexed_at,root_path) VALUES
('dirty','2026-12-22T16:13:52Z','{DIR}/dirty');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('dirty','2026-12-22T16:13:52Z','full','2026-12-22T16:13:52Z','complete',0,0,5,1,1);
INSERT INTO index_checkout(project,indexed_checkout_sha) VALUES
('dirty','{HEAD}');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('dirty',1,'Function','main','dirty.main','src/same.rs',1,1,'{}'),
('dirty',2,'Function','run','dirty.run','src/same.rs',1,1,'{}'),
('dirty',3,'Function','größe','dirty.größe','src/same.rs',1,1,'{}'),
('dirty',4,'Function','@utf8:odd','dirty.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('dirty',1,2,'CALLS','{}'),
('dirty',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
INSERT INTO index_coverage(project,rel_path,kind,detail) VALUES
('dirty','many/000.rs','parse_partial','1'),
('dirty','many/001.rs','parse_partial','1'),
('dirty','many/002.rs','parse_partial','1'),
('dirty','many/003.rs','parse_partial','1'),
('dirty','many/004.rs','parse_partial','1'),
('dirty','many/005.rs','parse_partial','1'),
('dirty','many/006.rs','parse_partial','1'),
('dirty','skip/000.rs','read','gone'),
('dirty','skip/001.rs','read','gone'),
('dirty','skip/002.rs','read','gone'),
('dirty','skip/003.rs','read','gone'),
('dirty','skip/004.rs','read','gone'),
('dirty','skip/005.rs','read','gone'),
('dirty','skip/006.rs','read','gone'),
('dirty','skip/007.rs','read','gone'),
('dirty','skip/008.rs','read','gone'),
('dirty','skip/009.rs','read','gone'),
('dirty','skip/010.rs','read','gone'),
('dirty','skip/011.rs','read','gone'),
('dirty','skip/012.rs','read','gone'),
('dirty','skip/013.rs','read','gone'),
('dirty','skip/014.rs','read','gone'),
('dirty','skip/015.rs','read','gone'),
('dirty','skip/016.rs','read','gone'),
('dirty','skip/017.rs','read','gone'),
('dirty','skip/018.rs','read','gone'),
('dirty','skip/019.rs','read','gone'),
('dirty','skip/020.rs','read','gone'),
('dirty','skip/021.rs','read','gone'),
('dirty','skip/022.rs','read','gone'),
('dirty','skip/023.rs','read','gone'),
('dirty','skip/024.rs','read','gone'),
('dirty','skip/025.rs','read','gone'),
('dirty','skip/026.rs','read','gone'),
('dirty','skip/027.rs','read','gone'),
('dirty','skip/028.rs','read','gone'),
('dirty','skip/029.rs','read','gone'),
('dirty','skip/030.rs','read','gone'),
('dirty','skip/031.rs','read','gone'),
('dirty','skip/032.rs','read','gone'),
('dirty','skip/033.rs','read','gone'),
('dirty','skip/034.rs','read','gone'),
('dirty','skip/035.rs','read','gone'),
('dirty','skip/036.rs','read','gone'),
('dirty','skip/037.rs','read','gone'),
('dirty','skip/038.rs','read','gone'),
('dirty','skip/039.rs','read','gone'),
('dirty','skip/040.rs','read','gone'),
('dirty','skip/041.rs','read','gone'),
('dirty','skip/042.rs','read','gone'),
('dirty','skip/043.rs','read','gone'),
('dirty','skip/044.rs','read','gone'),
('dirty','skip/045.rs','read','gone'),
('dirty','skip/046.rs','read','gone'),
('dirty','skip/047.rs','read','gone'),
('dirty','skip/048.rs','read','gone'),
('dirty','skip/049.rs','read','gone'),
('dirty','skip/050.rs','read','gone'),
('dirty','skip/051.rs','read','gone'),
('dirty','skip/052.rs','read','gone'),
('dirty','skip/053.rs','read','gone'),
('dirty','skip/054.rs','read','gone'),
('dirty','skip/055.rs','read','gone'),
('dirty','skip/056.rs','read','gone'),
('dirty','skip/057.rs','read','gone'),
('dirty','skip/058.rs','read','gone'),
('dirty','skip/059.rs','read','gone'),
('dirty','skip/060.rs','read','gone'),
('dirty','skip/061.rs','read','gone'),
('dirty','skip/062.rs','read','gone'),
('dirty','skip/063.rs','read','gone'),
('dirty','skip/064.rs','read','gone'),
('dirty','skip/065.rs','read','gone'),
('dirty','skip/066.rs','read','gone'),
('dirty','skip/067.rs','read','gone'),
('dirty','skip/068.rs','read','gone'),
('dirty','skip/069.rs','read','gone'),
('dirty','skip/070.rs','read','gone'),
('dirty','skip/071.rs','read','gone'),
('dirty','skip/072.rs','read','gone'),
('dirty','skip/073.rs','read','gone'),
('dirty','skip/074.rs','read','gone'),
('dirty','skip/075.rs','read','gone'),
('dirty','skip/076.rs','read','gone'),
('dirty','skip/077.rs','read','gone'),
('dirty','skip/078.rs','read','gone'),
('dirty','skip/079.rs','read','gone'),
('dirty','skip/080.rs','read','gone'),
('dirty','skip/081.rs','read','gone'),
('dirty','skip/082.rs','read','gone'),
('dirty','skip/083.rs','read','gone'),
('dirty','skip/084.rs','read','gone'),
('dirty','skip/085.rs','read','gone'),
('dirty','skip/086.rs','read','gone'),
('dirty','skip/087.rs','read','gone'),
('dirty','skip/088.rs','read','gone'),
('dirty','skip/089.rs','read','gone'),
('dirty','skip/090.rs','read','gone'),
('dirty','skip/091.rs','read','gone'),
('dirty','skip/092.rs','read','gone'),
('dirty','skip/093.rs','read','gone'),
('dirty','skip/094.rs','read','gone'),
('dirty','skip/095.rs','read','gone'),
('dirty','skip/096.rs','read','gone'),
('dirty','skip/097.rs','read','gone'),
('dirty','skip/098.rs','read','gone'),
('dirty','skip/099.rs','read','gone'),
('dirty','skip/100.rs','read','gone'),
('dirty','skip/101.rs','read','gone'),
('dirty','skip/102.rs','read','gone'),
('dirty','skip/103.rs','read','gone'),
('dirty','skip/104.rs','read','gone'),
('dirty','skip/105.rs','read','gone'),
('dirty','skip/106.rs','read','gone'),
('dirty','skip/107.rs','read','gone'),
('dirty','skip/108.rs','read','gone'),
('dirty','skip/109.rs','read','gone'),
('dirty','skip/110.rs','read','gone'),
('dirty','skip/111.rs','read','gone'),
('dirty','skip/112.rs','read','gone'),
('dirty','skip/113.rs','read','gone'),
('dirty','skip/114.rs','read','gone'),
('dirty','skip/115.rs','read','gone'),
('dirty','skip/116.rs','read','gone'),
('dirty','skip/117.rs','read','gone'),
('dirty','skip/118.rs','read','gone'),
('dirty','skip/119.rs','read','gone'),
('dirty','skip/120.rs','read','gone'),
('dirty','skip/121.rs','read','gone'),
('dirty','skip/122.rs','read','gone'),
('dirty','skip/123.rs','read','gone'),
('dirty','skip/124.rs','read','gone'),
('dirty','skip/125.rs','read','gone'),
('dirty','skip/126.rs','read','gone'),
('dirty','skip/127.rs','read','gone'),
('dirty','skip/128.rs','read','gone'),
('dirty','skip/129.rs','read','gone'),
('dirty','skip/130.rs','read','gone'),
('dirty','skip/131.rs','read','gone'),
('dirty','skip/132.rs','read','gone'),
('dirty','skip/133.rs','read','gone'),
('dirty','skip/134.rs','read','gone'),
('dirty','skip/135.rs','read','gone'),
('dirty','skip/136.rs','read','gone'),
('dirty','skip/137.rs','read','gone'),
('dirty','skip/138.rs','read','gone'),
('dirty','skip/139.rs','read','gone'),
('dirty','skip/140.rs','read','gone'),
('dirty','skip/141.rs','read','gone'),
('dirty','skip/142.rs','read','gone'),
('dirty','skip/143.rs','read','gone'),
('dirty','skip/144.rs','read','gone'),
('dirty','skip/145.rs','read','gone'),
('dirty','skip/146.rs','read','gone'),
('dirty','skip/147.rs','read','gone'),
('dirty','skip/148.rs','read','gone'),
('dirty','skip/149.rs','read','gone'),
('dirty','skip/150.rs','read','gone'),
('dirty','skip/151.rs','read','gone'),
('dirty','skip/152.rs','read','gone'),
('dirty','skip/153.rs','read','gone'),
('dirty','skip/154.rs','read','gone'),
('dirty','skip/155.rs','read','gone'),
('dirty','skip/156.rs','read','gone'),
('dirty','skip/157.rs','read','gone'),
('dirty','skip/158.rs','read','gone'),
('dirty','skip/159.rs','read','gone'),
('dirty','skip/160.rs','read','gone'),
('dirty','skip/161.rs','read','gone'),
('dirty','skip/162.rs','read','gone'),
('dirty','skip/163.rs','read','gone'),
('dirty','skip/164.rs','read','gone'),
('dirty','skip/165.rs','read','gone'),
('dirty','skip/166.rs','read','gone'),
('dirty','skip/167.rs','read','gone'),
('dirty','skip/168.rs','read','gone'),
('dirty','skip/169.rs','read','gone'),
('dirty','skip/170.rs','read','gone'),
('dirty','skip/171.rs','read','gone'),
('dirty','skip/172.rs','read','gone'),
('dirty','skip/173.rs','read','gone'),
('dirty','skip/174.rs','read','gone'),
('dirty','skip/175.rs','read','gone'),
('dirty','skip/176.rs','read','gone'),
('dirty','skip/177.rs','read','gone'),
('dirty','skip/178.rs','read','gone'),
('dirty','skip/179.rs','read','gone'),
('dirty','skip/180.rs','read','gone'),
('dirty','skip/181.rs','read','gone'),
('dirty','skip/182.rs','read','gone'),
('dirty','skip/183.rs','read','gone'),
('dirty','skip/184.rs','read','gone'),
('dirty','skip/185.rs','read','gone'),
('dirty','skip/186.rs','read','gone'),
('dirty','skip/187.rs','read','gone'),
('dirty','skip/188.rs','read','gone'),
('dirty','skip/189.rs','read','gone'),
('dirty','skip/190.rs','read','gone'),
('dirty','skip/191.rs','read','gone'),
('dirty','skip/192.rs','read','gone'),
('dirty','skip/193.rs','read','gone'),
('dirty','skip/194.rs','read','gone'),
('dirty','skip/195.rs','read','gone'),
('dirty','skip/196.rs','read','gone'),
('dirty','skip/197.rs','read','gone'),
('dirty','skip/198.rs','read','gone'),
('dirty','skip/199.rs','read','gone'),
('dirty','skip/200.rs','read','gone'),
('dirty','skip/201.rs','read','gone'),
('dirty','skip/202.rs','read','gone'),
('dirty','skip/203.rs','read','gone'),
('dirty','skip/204.rs','read','gone'),
('dirty','skip/205.rs','read','gone'),
('dirty','skip/206.rs','read','gone'),
('dirty','skip/207.rs','read','gone'),
('dirty','skip/208.rs','read','gone'),
('dirty','skip/209.rs','read','gone'),
('dirty','skip/210.rs','read','gone'),
('dirty','skip/211.rs','read','gone'),
('dirty','skip/212.rs','read','gone'),
('dirty','skip/213.rs','read','gone'),
('dirty','skip/214.rs','read','gone'),
('dirty','skip/215.rs','read','gone'),
('dirty','skip/216.rs','read','gone'),
('dirty','skip/217.rs','read','gone'),
('dirty','skip/218.rs','read','gone'),
('dirty','skip/219.rs','read','gone'),
('dirty','skip/220.rs','read','gone'),
('dirty','skip/221.rs','read','gone'),
('dirty','skip/222.rs','read','gone'),
('dirty','skip/223.rs','read','gone'),
('dirty','skip/224.rs','read','gone'),
('dirty','skip/225.rs','read','gone'),
('dirty','skip/226.rs','read','gone'),
('dirty','skip/227.rs','read','gone'),
('dirty','skip/228.rs','read','gone'),
('dirty','skip/229.rs','read','gone'),
('dirty','skip/230.rs','read','gone'),
('dirty','skip/231.rs','read','gone'),
('dirty','skip/232.rs','read','gone'),
('dirty','skip/233.rs','read','gone'),
('dirty','skip/234.rs','read','gone'),
('dirty','skip/235.rs','read','gone'),
('dirty','skip/236.rs','read','gone'),
('dirty','skip/237.rs','read','gone'),
('dirty','skip/238.rs','read','gone'),
('dirty','skip/239.rs','read','gone'),
('dirty','skip/240.rs','read','gone'),
('dirty','skip/241.rs','read','gone'),
('dirty','skip/242.rs','read','gone'),
('dirty','skip/243.rs','read','gone'),
('dirty','skip/244.rs','read','gone'),
('dirty','skip/245.rs','read','gone'),
('dirty','skip/246.rs','read','gone'),
('dirty','skip/247.rs','read','gone'),
('dirty','skip/248.rs','read','gone'),
('dirty','skip/249.rs','read','gone'),
('dirty','skip/250.rs','read','gone'),
('dirty','skip/251.rs','read','gone'),
('dirty','skip/252.rs','read','gone'),
('dirty','skip/253.rs','read','gone'),
('dirty','skip/254.rs','read','gone'),
('dirty','skip/255.rs','read','gone'),
('dirty','skip/256.rs','read','gone'),
('dirty','skip/257.rs','read','gone'),
('dirty','skip/258.rs','read','gone'),
('dirty','skip/259.rs','read','gone'),
('dirty','skip/260.rs','read','gone'),
('dirty','skip/261.rs','read','gone'),
('dirty','skip/262.rs','read','gone'),
('dirty','skip/263.rs','read','gone'),
('dirty','skip/264.rs','read','gone'),
('dirty','skip/265.rs','read','gone'),
('dirty','skip/266.rs','read','gone'),
('dirty','skip/267.rs','read','gone'),
('dirty','skip/268.rs','read','gone'),
('dirty','skip/269.rs','read','gone'),
('dirty','skip/270.rs','read','gone'),
('dirty','skip/271.rs','read','gone'),
('dirty','skip/272.rs','read','gone'),
('dirty','skip/273.rs','read','gone'),
('dirty','skip/274.rs','read','gone'),
('dirty','skip/275.rs','read','gone'),
('dirty','skip/276.rs','read','gone'),
('dirty','skip/277.rs','read','gone'),
('dirty','skip/278.rs','read','gone'),
('dirty','skip/279.rs','read','gone'),
('dirty','skip/280.rs','read','gone'),
('dirty','skip/281.rs','read','gone'),
('dirty','skip/282.rs','read','gone'),
('dirty','skip/283.rs','read','gone'),
('dirty','skip/284.rs','read','gone'),
('dirty','skip/285.rs','read','gone'),
('dirty','skip/286.rs','read','gone'),
('dirty','skip/287.rs','read','gone'),
('dirty','skip/288.rs','read','gone'),
('dirty','skip/289.rs','read','gone'),
('dirty','skip/290.rs','read','gone'),
('dirty','skip/291.rs','read','gone'),
('dirty','skip/292.rs','read','gone'),
('dirty','skip/293.rs','read','gone'),
('dirty','skip/294.rs','read','gone'),
('dirty','skip/295.rs','read','gone'),
('dirty','skip/296.rs','read','gone'),
('dirty','skip/297.rs','read','gone'),
('dirty','skip/298.rs','read','gone'),
('dirty','skip/299.rs','read','gone'),
('dirty','skip/300.rs','read','gone'),
('dirty','skip/301.rs','read','gone'),
('dirty','skip/302.rs','read','gone'),
('dirty','skip/303.rs','read','gone'),
('dirty','skip/304.rs','read','gone'),
('dirty','skip/305.rs','read','gone'),
('dirty','skip/306.rs','read','gone'),
('dirty','skip/307.rs','read','gone'),
('dirty','skip/308.rs','read','gone'),
('dirty','skip/309.rs','read','gone'),
('dirty','skip/310.rs','read','gone'),
('dirty','skip/311.rs','read','gone'),
('dirty','skip/312.rs','read','gone'),
('dirty','skip/313.rs','read','gone'),
('dirty','skip/314.rs','read','gone'),
('dirty','skip/315.rs','read','gone'),
('dirty','skip/316.rs','read','gone'),
('dirty','skip/317.rs','read','gone'),
('dirty','skip/318.rs','read','gone'),
('dirty','skip/319.rs','read','gone'),
('dirty','skip/320.rs','read','gone'),
('dirty','skip/321.rs','read','gone'),
('dirty','skip/322.rs','read','gone'),
('dirty','skip/323.rs','read','gone'),
('dirty','skip/324.rs','read','gone'),
('dirty','skip/325.rs','read','gone'),
('dirty','skip/326.rs','read','gone'),
('dirty','skip/327.rs','read','gone'),
('dirty','skip/328.rs','read','gone'),
('dirty','skip/329.rs','read','gone'),
('dirty','skip/330.rs','read','gone'),
('dirty','skip/331.rs','read','gone'),
('dirty','skip/332.rs','read','gone'),
('dirty','skip/333.rs','read','gone'),
('dirty','skip/334.rs','read','gone'),
('dirty','skip/335.rs','read','gone'),
('dirty','skip/336.rs','read','gone'),
('dirty','skip/337.rs','read','gone'),
('dirty','skip/338.rs','read','gone'),
('dirty','skip/339.rs','read','gone'),
('dirty','skip/340.rs','read','gone'),
('dirty','skip/341.rs','read','gone'),
('dirty','skip/342.rs','read','gone'),
('dirty','skip/343.rs','read','gone'),
('dirty','skip/344.rs','read','gone'),
('dirty','skip/345.rs','read','gone'),
('dirty','skip/346.rs','read','gone'),
('dirty','skip/347.rs','read','gone'),
('dirty','skip/348.rs','read','gone'),
('dirty','skip/349.rs','read','gone'),
('dirty','skip/350.rs','read','gone'),
('dirty','skip/351.rs','read','gone'),
('dirty','skip/352.rs','read','gone'),
('dirty','skip/353.rs','read','gone'),
('dirty','skip/354.rs','read','gone'),
('dirty','skip/355.rs','read','gone'),
('dirty','skip/356.rs','read','gone'),
('dirty','skip/357.rs','read','gone'),
('dirty','skip/358.rs','read','gone'),
('dirty','skip/359.rs','read','gone'),
('dirty','skip/360.rs','read','gone'),
('dirty','skip/361.rs','read','gone'),
('dirty','skip/362.rs','read','gone'),
('dirty','skip/363.rs','read','gone'),
('dirty','skip/364.rs','read','gone'),
('dirty','skip/365.rs','read','gone'),
('dirty','skip/366.rs','read','gone'),
('dirty','skip/367.rs','read','gone'),
('dirty','skip/368.rs','read','gone'),
('dirty','skip/369.rs','read','gone'),
('dirty','skip/370.rs','read','gone'),
('dirty','skip/371.rs','read','gone'),
('dirty','skip/372.rs','read','gone'),
('dirty','skip/373.rs','read','gone'),
('dirty','skip/374.rs','read','gone'),
('dirty','skip/375.rs','read','gone'),
('dirty','skip/376.rs','read','gone'),
('dirty','skip/377.rs','read','gone'),
('dirty','skip/378.rs','read','gone'),
('dirty','skip/379.rs','read','gone'),
('dirty','skip/380.rs','read','gone'),
('dirty','skip/381.rs','read','gone'),
('dirty','skip/382.rs','read','gone'),
('dirty','skip/383.rs','read','gone'),
('dirty','skip/384.rs','read','gone'),
('dirty','skip/385.rs','read','gone'),
('dirty','skip/386.rs','read','gone'),
('dirty','skip/387.rs','read','gone'),
('dirty','skip/388.rs','read','gone'),
('dirty','skip/389.rs','read','gone'),
('dirty','skip/390.rs','read','gone'),
('dirty','skip/391.rs','read','gone'),
('dirty','skip/392.rs','read','gone'),
('dirty','skip/393.rs','read','gone'),
('dirty','skip/394.rs','read','gone'),
('dirty','skip/395.rs','read','gone'),
('dirty','skip/396.rs','read','gone'),
('dirty','skip/397.rs','read','gone'),
('dirty','skip/398.rs','read','gone'),
('dirty','skip/399.rs','read','gone'),
('dirty','skip/400.rs','read','gone'),
('dirty','skip/401.rs','read','gone'),
('dirty','skip/402.rs','read','gone'),
('dirty','skip/403.rs','read','gone'),
('dirty','skip/404.rs','read','gone'),
('dirty','skip/405.rs','read','gone'),
('dirty','skip/406.rs','read','gone'),
('dirty','skip/407.rs','read','gone'),
('dirty','skip/408.rs','read','gone'),
('dirty','skip/409.rs','read','gone'),
('dirty','skip/410.rs','read','gone'),
('dirty','skip/411.rs','read','gone'),
('dirty','skip/412.rs','read','gone'),
('dirty','skip/413.rs','read','gone'),
('dirty','skip/414.rs','read','gone'),
('dirty','skip/415.rs','read','gone'),
('dirty','skip/416.rs','read','gone'),
('dirty','skip/417.rs','read','gone'),
('dirty','skip/418.rs','read','gone'),
('dirty','skip/419.rs','read','gone'),
('dirty','skip/420.rs','read','gone'),
('dirty','skip/421.rs','read','gone'),
('dirty','skip/422.rs','read','gone'),
('dirty','skip/423.rs','read','gone'),
('dirty','skip/424.rs','read','gone'),
('dirty','skip/425.rs','read','gone'),
('dirty','skip/426.rs','read','gone'),
('dirty','skip/427.rs','read','gone'),
('dirty','skip/428.rs','read','gone'),
('dirty','skip/429.rs','read','gone'),
('dirty','skip/430.rs','read','gone'),
('dirty','skip/431.rs','read','gone'),
('dirty','skip/432.rs','read','gone'),
('dirty','skip/433.rs','read','gone'),
('dirty','skip/434.rs','read','gone'),
('dirty','skip/435.rs','read','gone'),
('dirty','skip/436.rs','read','gone'),
('dirty','skip/437.rs','read','gone'),
('dirty','skip/438.rs','read','gone'),
('dirty','skip/439.rs','read','gone'),
('dirty','skip/440.rs','read','gone'),
('dirty','skip/441.rs','read','gone'),
('dirty','skip/442.rs','read','gone'),
('dirty','skip/443.rs','read','gone'),
('dirty','skip/444.rs','read','gone'),
('dirty','skip/445.rs','read','gone'),
('dirty','skip/446.rs','read','gone'),
('dirty','skip/447.rs','read','gone'),
('dirty','skip/448.rs','read','gone'),
('dirty','skip/449.rs','read','gone'),
('dirty','skip/450.rs','read','gone'),
('dirty','skip/451.rs','read','gone'),
('dirty','skip/452.rs','read','gone'),
('dirty','skip/453.rs','read','gone'),
('dirty','skip/454.rs','read','gone'),
('dirty','skip/455.rs','read','gone'),
('dirty','skip/456.rs','read','gone'),
('dirty','skip/457.rs','read','gone'),
('dirty','skip/458.rs','read','gone'),
('dirty','skip/459.rs','read','gone'),
('dirty','skip/460.rs','read','gone'),
('dirty','skip/461.rs','read','gone'),
('dirty','skip/462.rs','read','gone'),
('dirty','skip/463.rs','read','gone'),
('dirty','skip/464.rs','read','gone'),
('dirty','skip/465.rs','read','gone'),
('dirty','skip/466.rs','read','gone'),
('dirty','skip/467.rs','read','gone'),
('dirty','skip/468.rs','read','gone'),
('dirty','skip/469.rs','read','gone'),
('dirty','skip/470.rs','read','gone'),
('dirty','skip/471.rs','read','gone'),
('dirty','skip/472.rs','read','gone'),
('dirty','skip/473.rs','read','gone'),
('dirty','skip/474.rs','read','gone'),
('dirty','skip/475.rs','read','gone'),
('dirty','skip/476.rs','read','gone'),
('dirty','skip/477.rs','read','gone'),
('dirty','skip/478.rs','read','gone'),
('dirty','skip/479.rs','read','gone'),
('dirty','skip/480.rs','read','gone'),
('dirty','skip/481.rs','read','gone'),
('dirty','skip/482.rs','read','gone'),
('dirty','skip/483.rs','read','gone'),
('dirty','skip/484.rs','read','gone'),
('dirty','skip/485.rs','read','gone'),
('dirty','skip/486.rs','read','gone'),
('dirty','skip/487.rs','read','gone'),
('dirty','skip/488.rs','read','gone'),
('dirty','skip/489.rs','read','gone'),
('dirty','skip/490.rs','read','gone'),
('dirty','skip/491.rs','read','gone'),
('dirty','skip/492.rs','read','gone'),
('dirty','skip/493.rs','read','gone'),
('dirty','skip/494.rs','read','gone'),
('dirty','skip/495.rs','read','gone'),
('dirty','skip/496.rs','read','gone'),
('dirty','skip/497.rs','read','gone'),
('dirty','skip/498.rs','read','gone'),
('dirty','skip/499.rs','read','gone'),
('dirty','skip/500.rs','read','gone'),
('dirty','dir0','not_indexed_dir',''),
('dirty','dir1','not_indexed_dir',''),
('dirty','dir2','not_indexed_dir',''),
('dirty','dir3','not_indexed_dir',''),
('dirty','dir4','not_indexed_dir',''),
('dirty','dir5','not_indexed_dir',''),
('dirty','u/000.rs','unresolved_calls','[]'),
('dirty','u/001.rs','unresolved_calls','[]'),
('dirty','u/002.rs','unresolved_calls','[]'),
('dirty','u/003.rs','unresolved_calls','[]'),
('dirty','u/004.rs','unresolved_calls','[]'),
('dirty','u/005.rs','unresolved_calls','[]');
-- graph: moved
INSERT INTO projects(name,indexed_at,root_path) VALUES
('moved','2026-12-22T16:13:52Z','{DIR}/dirty');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('moved','2026-12-22T16:13:52Z','full','2026-12-22T16:13:52Z','truncated',3,2,5,0,0);
INSERT INTO index_checkout(project,indexed_checkout_sha) VALUES
('moved','0000000000000000000000000000000000000000');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('moved',1,'Function','main','moved.main','src/same.rs',1,1,'{}'),
('moved',2,'Function','run','moved.run','src/same.rs',1,1,'{}'),
('moved',3,'Function','größe','moved.größe','src/same.rs',1,1,'{}'),
('moved',4,'Function','@utf8:odd','moved.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('moved',1,2,'CALLS','{}'),
('moved',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
-- graph: stale
INSERT INTO projects(name,indexed_at,root_path) VALUES
('stale','2026-12-22T16:13:52Z','{DIR}/clean');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('stale','2025-01-01T00:00:00Z','full','2026-12-22T16:13:52Z','complete',0,0,5,1,1);
INSERT INTO index_checkout(project,indexed_checkout_sha) VALUES
('stale','1111111111111111111111111111111111111111');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('stale',1,'Function','main','stale.main','src/same.rs',1,1,'{}'),
('stale',2,'Function','run','stale.run','src/same.rs',1,1,'{}'),
('stale',3,'Function','größe','stale.größe','src/same.rs',1,1,'{}'),
('stale',4,'Function','@utf8:odd','stale.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('stale',1,2,'CALLS','{}'),
('stale',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
INSERT INTO file_hashes(project,rel_path,sha256,mtime_ns,size) VALUES
('stale','src/same.rs','b6a98d9ce9a2d9149288fa3df42d377c3e42737afdcdaf714e33c0a100b51060',1700000000000000000,6);
-- graph: cut
INSERT INTO projects(name,indexed_at,root_path) VALUES
('cut','2026-12-22T16:13:52Z','{DIR}/clean');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('cut','2026-12-22T16:13:52Z','full','2026-12-22T16:13:52Z','truncated',0,0,5,1,1);
INSERT INTO index_checkout(project,indexed_checkout_sha) VALUES
('cut','{HEAD}');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('cut',1,'Function','main','cut.main','src/same.rs',1,1,'{}'),
('cut',2,'Function','run','cut.run','src/same.rs',1,1,'{}'),
('cut',3,'Function','größe','cut.größe','src/same.rs',1,1,'{}'),
('cut',4,'Function','@utf8:odd','cut.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('cut',1,2,'CALLS','{}'),
('cut',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
INSERT INTO file_hashes(project,rel_path,sha256,mtime_ns,size) VALUES
('cut','src/same.rs','b6a98d9ce9a2d9149288fa3df42d377c3e42737afdcdaf714e33c0a100b51060',1700000000000000000,6),
('cut','src/edited.rs','5da8f23decf397b13f4f55b6fb8a61936238bfe08ed9d901132974f1beccc45c',1700000000000000000,6);
-- graph: bare
INSERT INTO projects(name,indexed_at,root_path) VALUES
('bare','2026-12-22T16:13:52Z','{DIR}/plain');
-- graph: untracked
INSERT INTO projects(name,indexed_at,root_path) VALUES
('untracked','2026-12-22T16:13:52Z','{DIR}/untracked');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('untracked','2026-12-22T16:13:52Z','full','2026-12-22T16:13:52Z','complete',0,0,5,1,1);
INSERT INTO index_checkout(project,indexed_checkout_sha) VALUES
('untracked','{HEAD}');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('untracked',1,'Function','main','untracked.main','src/same.rs',1,1,'{}'),
('untracked',2,'Function','run','untracked.run','src/same.rs',1,1,'{}'),
('untracked',3,'Function','größe','untracked.größe','src/same.rs',1,1,'{}'),
('untracked',4,'Function','@utf8:odd','untracked.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('untracked',1,2,'CALLS','{}'),
('untracked',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
-- graph: gone
INSERT INTO projects(name,indexed_at,root_path) VALUES
('gone','2026-12-22T16:13:52Z','{DIR}/gone');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('gone','2026-12-22T16:13:52Z','full','2026-12-22T16:13:52Z','complete',0,0,5,1,1);
INSERT INTO index_checkout(project,indexed_checkout_sha) VALUES
('gone','{HEAD}');
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('gone',1,'Function','main','gone.main','src/same.rs',1,1,'{}'),
('gone',2,'Function','run','gone.run','src/same.rs',1,1,'{}'),
('gone',3,'Function','größe','gone.größe','src/same.rs',1,1,'{}'),
('gone',4,'Function','@utf8:odd','gone.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('gone',1,2,'CALLS','{}'),
('gone',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
INSERT INTO doc_link_unresolved(project,rel_path,line,syntax,raw,reason) VALUES
('gone','a.rs',1,'x','y','invented'),
('gone','b.rs',1,'x','y','@utf8:invented'),
('gone','',0,'','','error'),
('gone','c.rs',1,'x','y','missing');
-- graph: rootless
INSERT INTO projects(name,indexed_at,root_path) VALUES
('rootless','2026-12-22T16:13:52Z','');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('rootless','2026-12-22T16:13:52Z','full','2026-12-22T16:13:52Z','complete',0,0,5,1,1);
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('rootless',1,'Function','main','rootless.main','src/same.rs',1,1,'{}'),
('rootless',2,'Function','run','rootless.run','src/same.rs',1,1,'{}'),
('rootless',3,'Function','größe','rootless.größe','src/same.rs',1,1,'{}'),
('rootless',4,'Function','@utf8:odd','rootless.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('rootless',1,2,'CALLS','{}'),
('rootless',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
-- graph: oddroot
INSERT INTO projects(name,indexed_at,root_path) VALUES
('oddroot','2026-12-22T16:13:52Z','{DIR}/a	b/');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('oddroot','2026-12-22T16:13:52Z','full','2026-12-22T16:13:52Z','complete',0,0,5,1,1);
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('oddroot',1,'Function','main','oddroot.main','src/same.rs',1,1,'{}'),
('oddroot',2,'Function','run','oddroot.run','src/same.rs',1,1,'{}'),
('oddroot',3,'Function','größe','oddroot.größe','src/same.rs',1,1,'{}'),
('oddroot',4,'Function','@utf8:odd','oddroot.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('oddroot',1,2,'CALLS','{}'),
('oddroot',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
-- graph: legacy
INSERT INTO projects(name,indexed_at,root_path) VALUES
('legacy','2026-12-22T16:13:52Z','{DIR}/legacy');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('legacy','2026-12-22T16:13:52Z','full','2026-12-22T16:13:52Z','complete',0,0,5,1,1);
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('legacy',1,'Function','main','legacy.main','src/same.rs',1,1,'{}'),
('legacy',2,'Function','run','legacy.run','src/same.rs',1,1,'{}'),
('legacy',3,'Function','größe','legacy.größe','src/same.rs',1,1,'{}'),
('legacy',4,'Function','@utf8:odd','legacy.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('legacy',1,2,'CALLS','{}'),
('legacy',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
-- graph: blank
INSERT INTO projects(name,indexed_at,root_path) VALUES
('blank','2026-12-22T16:13:52Z','{DIR}/blank');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('blank','2026-12-22T16:13:52Z','full','2026-12-22T16:13:52Z','complete',0,0,5,1,1);
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('blank',1,'Function','main','blank.main','src/same.rs',1,1,'{}'),
('blank',2,'Function','run','blank.run','src/same.rs',1,1,'{}'),
('blank',3,'Function','größe','blank.größe','src/same.rs',1,1,'{}'),
('blank',4,'Function','@utf8:odd','blank.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('blank',1,2,'CALLS','{}'),
('blank',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
-- graph: nonodes
INSERT INTO projects(name,indexed_at,root_path) VALUES
('nonodes','2026-12-22T16:13:52Z','{DIR}/plain');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('nonodes','2026-12-22T16:13:52Z','full','2026-12-22T16:13:52Z','complete',0,0,5,1,1);
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('nonodes',1,'Function','main','nonodes.main','src/same.rs',1,1,'{}'),
('nonodes',2,'Function','run','nonodes.run','src/same.rs',1,1,'{}'),
('nonodes',3,'Function','größe','nonodes.größe','src/same.rs',1,1,'{}'),
('nonodes',4,'Function','@utf8:odd','nonodes.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('nonodes',1,2,'CALLS','{}'),
('nonodes',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
PRAGMA foreign_keys=OFF; DROP TABLE nodes;
-- graph: noedges
INSERT INTO projects(name,indexed_at,root_path) VALUES
('noedges','2026-12-22T16:13:52Z','{DIR}/plain');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('noedges','2026-12-22T16:13:52Z','full','2026-12-22T16:13:52Z','complete',0,0,5,1,1);
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('noedges',1,'Function','main','noedges.main','src/same.rs',1,1,'{}'),
('noedges',2,'Function','run','noedges.run','src/same.rs',1,1,'{}'),
('noedges',3,'Function','größe','noedges.größe','src/same.rs',1,1,'{}'),
('noedges',4,'Function','@utf8:odd','noedges.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('noedges',1,2,'CALLS','{}'),
('noedges',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
DROP TABLE edges;
-- graph: neither
INSERT INTO projects(name,indexed_at,root_path) VALUES
('neither','2026-12-22T16:13:52Z','{DIR}/plain');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('neither','2026-12-22T16:13:52Z','full','2026-12-22T16:13:52Z','complete',0,0,5,1,1);
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('neither',1,'Function','main','neither.main','src/same.rs',1,1,'{}'),
('neither',2,'Function','run','neither.run','src/same.rs',1,1,'{}'),
('neither',3,'Function','größe','neither.größe','src/same.rs',1,1,'{}'),
('neither',4,'Function','@utf8:odd','neither.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('neither',1,2,'CALLS','{}'),
('neither',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
PRAGMA foreign_keys=OFF; DROP TABLE edges; DROP TABLE nodes;
-- graph: nocoverage
INSERT INTO projects(name,indexed_at,root_path) VALUES
('nocoverage','2026-12-22T16:13:52Z','{DIR}/plain');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('nocoverage','2026-12-22T16:13:52Z','full','2026-12-22T16:13:52Z','complete',0,0,5,1,1);
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('nocoverage',1,'Function','main','nocoverage.main','src/same.rs',1,1,'{}'),
('nocoverage',2,'Function','run','nocoverage.run','src/same.rs',1,1,'{}'),
('nocoverage',3,'Function','größe','nocoverage.größe','src/same.rs',1,1,'{}'),
('nocoverage',4,'Function','@utf8:odd','nocoverage.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('nocoverage',1,2,'CALLS','{}'),
('nocoverage',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
PRAGMA foreign_keys=OFF; DROP TABLE index_unresolved_candidates; DROP TABLE index_coverage; DROP TABLE doc_link_unresolved; CREATE TABLE doc_link_unresolved(project TEXT);
-- graph: old
INSERT INTO projects(name,indexed_at,root_path) VALUES
('old','2026-12-22T16:13:52Z','{DIR}/plain');
INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete,unresolved_calls_complete) VALUES
('old','2026-12-22T16:13:52Z','full','2026-12-22T16:13:52Z','complete',0,0,5,1,1);
INSERT INTO nodes(project,id,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES
('old',1,'Function','main','old.main','src/same.rs',1,1,'{}'),
('old',2,'Function','run','old.run','src/same.rs',1,1,'{}'),
('old',3,'Function','größe','old.größe','src/same.rs',1,1,'{}'),
('old',4,'Function','@utf8:odd','old.@utf8:odd','src/same.rs',1,1,'{}');
INSERT INTO edges(project,source_id,target_id,type,properties) VALUES
('old',1,2,'CALLS','{}'),
('old',2,3,'MENTIONS','{}');
CREATE TABLE IF NOT EXISTS doc_link_unresolved (project TEXT NOT NULL, rel_path TEXT NOT NULL, line INTEGER NOT NULL DEFAULT 0, syntax TEXT NOT NULL DEFAULT '', raw TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL);
INSERT INTO project_summaries(project,summary,source_hash,created_at,updated_at) VALUES
('old','# Kept

## STACK
C
','','2026-12-22T16:13:52Z','2026-12-22T16:13:52Z');
