The provider logos are displayed for attribution only. They are the property of their respective owners.

* `google-maps.png`: official outlined Google Maps 2× logo from the [Map Tiles API attribution assets](https://developers.google.com/maps/documentation/tile/policies#google-maps-logo).
* `mapbox.png`: official [Mapbox GL JS control logo](https://github.com/mapbox/mapbox-gl-js/blob/main/src/css/svg/mapboxgl-ctrl-logo.svg), rasterized at twice its normal size without altering the artwork.

# Native globe land

`land-110m.bin` is a quantized, indexed mesh derived from Natural Earth **1:110m Physical Vectors — Land** (Natural Earth v5.1.2). Made with Natural Earth. Map data is [public domain](https://www.naturalearthdata.com/about/terms-of-use/); this file does not contain map tiles, provider keys or tracking.

Regenerate with Python 3 and Shapely 2.1.2:

```sh
curl -fLO https://raw.githubusercontent.com/nvkelso/natural-earth-vector/v5.1.2/geojson/ne_110m_land.geojson
python build_globe_land.py ne_110m_land.geojson land-110m.bin
```

The mesh is coarse global context, not a navigational basemap. Binary format (little endian): unsigned 32-bit vertex count, that many pairs of signed 16-bit lon/lat in hundredths of a degree, then triples of unsigned 16-bit vertex indices.
