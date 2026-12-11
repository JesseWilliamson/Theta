# Point elevation in query results

Theta separates the horizontal map position and the vertical value for a SQL result.
A geometry column with 3D points exposes an extra field in map layer settings:

- **Geometry altitude (m)**: the point's ellipsoidal height in metres. This is
  defined by standard [GeoJSON (RFC 7946)](https://www.rfc-editor.org/rfc/rfc7946#section-4)
  or an explicit WGS 84 3D (EPSG:4979) or GDA2020 3D (EPSG:7843) tag. The
  source SRID is retained, and Theta does not transform between ellipsoids or
  treat either height as mean sea level or Australian Height Datum (AHD).
- **Geometry Z (source units)**: a finite Z that Theta has not identified as
  ellipsoidal metres. To use it as ellipsoidal altitude, establish its vertical
  datum and units, apply any required conversion in the query, and return a
  clearly named numeric column. A 2D CRS alone does not establish vertical units;
  GDA2020 2D (EPSG:7844) therefore does not qualify.
  GDA2020 + AHD (EPSG:9463) is a compound CRS, not supported for globe placement
  or automatic altitude. Its Z is retained unchanged, not relabelled as
  ellipsoidal metres. AHD conversion needs an appropriate model such as
  [AUSGeoid2020](https://www.ga.gov.au/scientific-topics/positioning-navigation/positioning-australia/geodesy/ahdgm/ausgeoid2020).

For geographic WKT/EWKB, Theta reads coordinates in database X/Y order
(longitude, latitude). The globe is a visual preview, not a survey-grade
coordinate or datum conversion. See the
[Australian Geospatial Reference System compendium](https://www.icsm.gov.au/sites/default/files/2022-08/AGRS_Compendium_20220816.pdf#page=106)
for the GDA2020 CRS definitions.

2D/empty points, null heights, and M (measure) values have no elevation. Negative
heights remain negative. This currently exposes Z for a single point per
result cell, not independent altitudes on the vertices of lines, polygons, or
collections. It does not change the existing 2D geometry export or query results.
Where Globe → 3D height is available, only verified ellipsoidal geometry is selected as altitude
automatically. The metric menus exclude raw Z. A regular query column is
available as altitude only if you explicitly choose to assume it is in metres.
Relative bars can still use raw Z or another numeric column, and their tooltip
does not imply a vertical unit. Column aliases do not change geometry provenance.

For example, in PostgreSQL with PostGIS:

```sql
SELECT 'Newcastle' AS name,
       ST_GeomFromEWKT('SRID=7843;POINT Z (151.78 -32.93 42)') AS geom,
       82 AS sample_count;
```
