-- One deployment-wide quota, shared by every API process using this database.
CREATE TABLE signup_admission (
 singleton BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK(singleton),
 window_started TIMESTAMPTZ NOT NULL,
 requests INTEGER NOT NULL CHECK(requests > 0)
);
