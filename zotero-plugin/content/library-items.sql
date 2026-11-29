SELECT
  att.key AS item_key,
  parent.key AS parent_key,
  COALESCE(
    (SELECT v.value FROM itemData id JOIN fields f ON id.fieldID=f.fieldID JOIN itemDataValues v ON id.valueID=v.valueID WHERE id.itemID=COALESCE(parent.itemID, att.itemID) AND f.fieldName='title' LIMIT 1),
    (SELECT v.value FROM itemData id JOIN fields f ON id.fieldID=f.fieldID JOIN itemDataValues v ON id.valueID=v.valueID WHERE id.itemID=att.itemID AND f.fieldName='title' LIMIT 1),
    ia.path
  ) AS title,
  (SELECT group_concat(COALESCE(NULLIF(c.lastName,''), c.firstName), ', ')
   FROM (SELECT ic.creatorID FROM itemCreators ic WHERE ic.itemID=COALESCE(parent.itemID, att.itemID) ORDER BY ic.orderIndex LIMIT 3) sub
   JOIN creators c ON c.creatorID=sub.creatorID) AS creators,
  (SELECT v.value FROM itemData id JOIN fields f ON id.fieldID=f.fieldID JOIN itemDataValues v ON id.valueID=v.valueID WHERE id.itemID=COALESCE(parent.itemID, att.itemID) AND f.fieldName='date' LIMIT 1) AS date,
  (SELECT v.value FROM itemData id JOIN fields f ON id.fieldID=f.fieldID JOIN itemDataValues v ON id.valueID=v.valueID WHERE id.itemID=COALESCE(parent.itemID, att.itemID) AND f.fieldName='publicationTitle' LIMIT 1) AS journal,
  ia.path AS raw_path,
  lib.type AS library_type,
  grp.groupID AS group_id,
  (SELECT group_concat(ci.collectionID, ',')
   FROM collectionItems ci
   WHERE ci.itemID = COALESCE(parent.itemID, att.itemID) OR ci.itemID = att.itemID) AS collection_ids
FROM itemAttachments ia
JOIN items att ON att.itemID = ia.itemID
JOIN libraries lib ON lib.libraryID = att.libraryID
LEFT JOIN groups grp ON grp.libraryID = att.libraryID
LEFT JOIN items parent ON parent.itemID = ia.parentItemID
LEFT JOIN deletedItems da ON da.itemID = att.itemID
LEFT JOIN deletedItems dp ON dp.itemID = parent.itemID
WHERE ia.contentType = 'application/pdf'
  AND da.itemID IS NULL
  AND dp.itemID IS NULL
ORDER BY att.dateModified DESC
LIMIT 500;
