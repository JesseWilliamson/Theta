#version 330 core
layout(location=0) in vec2 pos;
layout(location=1) in uint layer;
uniform vec4 paints[32];
layout(location=2) in vec2 displacement;
uniform float stroke;
uniform int passKind;
uniform vec3 water, origin, lens;
uniform vec4 view;
flat out vec4 color;
centroid out vec2 local;

void main(){
    if (passKind==3) {
        local=vec2(gl_VertexID&1,gl_VertexID>>1);
        gl_Position=vec4(local*2.-1.,0.,1.);
        color=vec4(1.);
        return;
    }
    local=passKind==1 ? 512.*vec2(gl_VertexID&1,gl_VertexID>>1) : pos+stroke*displacement;
    vec2 ground=origin.xy+origin.z*local;
    vec2 p=mat2(view.z,view.w,-view.w,view.z)*ground;
    float w=1.-p.y*lens.x*lens.z;
    gl_Position=vec4(vec2(p.x,p.y*lens.y)*view.xy,w-.2,w);
    color=passKind==1?vec4(water,1.):paints[layer];
    if(color.a==0.)gl_Position=vec4(2.,2.,2.,1.);
}
