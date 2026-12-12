#version 330 core
layout(location=0) in vec2 pos;
layout(location=1) in vec4 rgb;
layout(location=2) in vec2 displacement;
uniform float stroke;
uniform int passKind;
uniform bool dark;
uniform vec3 water, origin, lens;
uniform vec4 view;
out vec3 color;
centroid out vec2 local;

vec3 lit(vec3 source) {
    if (source.b > source.r+.29 && source.g > source.r+.18) return water;
    if (!dark) return source;
    float l = dot(source,vec3(.30,.58,.12));
    if (source.g>source.r+.038 && source.g>source.b+.028)
        return vec3(.225,.315,.287)*l*1.18;
    if (any(notEqual(displacement,vec2(0.)))) {
        if (l>.90) return vec3(.233,.251,.302);
        if (l>.82) return vec3(.273,.298,.354);
        return source.b-source.r>.07?vec3(.308,.334,.397):vec3(.166,.186,.233);
    }
    return mix(vec3(.118,.15,.209),vec3(.258,.28,.334),smoothstep(.83,.98,l));
}

void main(){
    if (passKind==3) {
        local=vec2(gl_VertexID&1,gl_VertexID>>1);
        gl_Position=vec4(local*2.-1.,0.,1.);
        color=vec3(1.);
        return;
    }
    local=passKind==1 ? 512.*vec2(gl_VertexID&1,gl_VertexID>>1) : pos+stroke*displacement;
    vec2 ground=origin.xy+origin.z*local;
    vec2 p=mat2(view.z,view.w,-view.w,view.z)*ground;
    float w=1.-p.y*lens.x*lens.z;
    gl_Position=vec4(vec2(p.x,p.y*lens.y)*view.xy,w-.2,w);
    color=passKind==1?water:lit(rgb.rgb);
}
