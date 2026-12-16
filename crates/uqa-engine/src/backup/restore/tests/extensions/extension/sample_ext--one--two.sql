DROP TABLE log;
CREATE TABLE final_log (n int);
INSERT INTO final_log SELECT id+1 FROM dep_value;
