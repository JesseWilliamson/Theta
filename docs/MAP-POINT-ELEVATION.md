# Point elevation in query results

Theta separates the horizontal map position and the vertical value for a SQL result.
A geometry column with 3D points exposes an extra field in map layer settings:

- **Geometry altitude (m)**: the point's ellipsoidal height in metres. This is
  defined by standard [GeoJSON (RFC 7946)](https://www.rfc-editor.org/rfc/rfc7946#section-4)
  or an explicit [EPSG:4979](https://www.iogp.org/wp-content/uploads/2019/09/373-07-02.pdf#page=100)
  tag. It isn't elevation above mean sea level.
- **Geometry Z (source units)**: a finite Z value whose vertical units are not
  established by the source. To use it as altitude, convert it to metres in the
  query and give the result an explicit column name. A 2D CRS alone does not
  establish vertical units.

2D/empty points, null heights, and M (measure) values have no elevation. Negative
heights remain negative. This currently exposes Z for a single point per
result cell, not independent altitudes on the vertices of lines, polygons, or
collections. It does not change the existing 2D geometry export or query results.
You can also return altitude or a thematic bar metric as its own numeric column.

For example, in PostgreSQL with PostGIS:

```sql
SELECT 'Newcastle' AS name,
       ST_GeomFromEWKT('SRID=4979;POINT Z (151.78 -32.93 42)') AS geom,
       82 AS sample_count;
```
