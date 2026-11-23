-- A remote comment is evidence for only one logical publication operation.
CREATE UNIQUE INDEX github_comment_receipt_identity
ON github_comment_publications(tenant_id, installation_id, repository, comment_id)
WHERE comment_id IS NOT NULL;
