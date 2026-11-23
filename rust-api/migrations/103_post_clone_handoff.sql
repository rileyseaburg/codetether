-- Acknowledgement is pinned to the gateway that accepted the child linkage.
ALTER TABLE post_clone_admissions ADD COLUMN handoff_gateway TEXT;
