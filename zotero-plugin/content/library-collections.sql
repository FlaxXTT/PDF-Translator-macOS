SELECT c.collectionID AS collection_id, c.collectionName AS name, c.parentCollectionID AS parent_id
FROM collections c
LEFT JOIN deletedCollections dc ON dc.collectionID = c.collectionID
WHERE dc.collectionID IS NULL
ORDER BY c.collectionName COLLATE NOCASE;
