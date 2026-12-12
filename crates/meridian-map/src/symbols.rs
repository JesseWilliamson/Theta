pub fn poi_icon(kind: &str) -> Option<u8> {
    Some(match kind {
        "ferry_terminal" | "cruise_terminal" => 1,
        "station" | "bus_station" | "subway_entrance" => 2,
        "park" | "garden" | "playground" | "nature_reserve" | "wood" => 3,
        "museum" | "viewpoint" | "attraction" | "monument" | "gallery" | "theatre" | "art_gallery"
        | "arts_centre" | "place_of_worship" => 4,
        "hotel" | "hostel" => 5,
        "restaurant" | "cafe" | "bar" | "bakery" | "pub" | "fast_food" => 6,
        "mall" | "supermarket" | "clothes" | "gift" | "department_store" => 7,
        "hospital" | "pharmacy" | "clinic" => 10,
        "memorial" | "artwork" | "information" | "bench" | "tree" | "waste_basket" | "bus_stop"
        | "parking_entrance" => return None,
        _ => 11,
    })
}
