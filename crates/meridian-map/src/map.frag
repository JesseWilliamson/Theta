#version 330 core
in vec3 color;
// Clip buffered features at a covered sample along tilted tile edges.
centroid in vec2 local;
out vec4 frag;
uniform int passKind;
uniform bool dark;
uniform vec3 lens;
void main(){
    if (passKind==3) {
        // Signed elevation of this screen ray relative to the ground horizon.
        float ray=lens.y+(.5-local.y)*lens.x/1.5;
        vec3 horizon=dark?vec3(.16,.205,.295):vec3(.961,.978,.995);
        vec3 sky=dark?vec3(.030,.054,.115):vec3(.57,.79,1.);
        float falloff=1.-exp(24.*min(ray,0.));
        frag=vec4(mix(horizon,sky,falloff),1.-smoothstep(.095,.228,ray));
        return;
    }
    if (any(lessThan(local,vec2(0))) || any(greaterThanEqual(local,vec2(512)))) discard;
    frag=vec4(color,1.);
}
