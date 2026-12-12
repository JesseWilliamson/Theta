#version 330 core
uniform sampler2D fontAtlas;
uniform bool dark;
uniform vec3 routePaint,routeInk;
in vec2 uv;in float invDepth;
flat in int kind;
out vec4 frag;
float box(vec2 p,vec2 r){vec2 d=abs(p)-r;return length(max(d,0.))+min(max(d.x,d.y),0.);}
vec3 tint(int i){
 if(i==1||i==2)return vec3(.15,.38,.76);
 if(i==3)return vec3(.10,.52,.26);
 if(i==4)return vec3(.82,.21,.52);
 if(i==5)return vec3(.43,.34,.80);
 if(i==6)return vec3(.87,.35,.06);
 if(i==7)return vec3(.14,.45,.76);
 if(i==8)return vec3(.13,.39,.67);
 if(i==10)return vec3(.85,.23,.29);
 if(i==11)return vec3(.29,.39,.48);
 if(i==9)return vec3(.31,.36,.43);
 return vec3(.13,.20,.27);
}
float symbol(int i,vec2 p){
 float x=p.x,y=p.y;
 if(i==1){
  float cabin=max(box(p+vec2(0,1.8),vec2(3.,2.2)),-box(p+vec2(0,1.9),vec2(1.8,.85)));
  float hull=max(abs(y-1.6)-1.4,abs(x)+y*.55-5.);
  return min(min(cabin,hull),box(p-vec2(0,4.5),vec2(4.,.45)));
 }
 if(i==2)return max(box(p,vec2(3.2,4.))-.5,-min(box(p+vec2(0,1.4),vec2(2.4,1.4)),length(vec2(abs(x)-1.8,y-2.))-.85));
 if(i==3)return min(length(p+vec2(0,1.4))-3.8,box(p-vec2(0,3.),vec2(.85,2.)));
 if(i==4)return max(min(box(p-vec2(0,.6),vec2(5.,3.4))-.4,box(p+vec2(0,3.),vec2(2.,1.))),1.-abs(length(p-vec2(0,.6))-1.95)-.25);
 if(i==5)return min(min(box(p-vec2(0,1.5),vec2(5.,1.6)),box(p+vec2(4.,0),vec2(.8,4.))),min(length(p+vec2(1.9,1.7))-1.2,box(p-vec2(2.5,-1.1),vec2(2.3,1.3))));
 if(i==6)return min(min(box(p-vec2(-2.4,0),vec2(.7,5.)),box(p-vec2(2.6,0),vec2(.7,5.))),min(length(p-vec2(2.6,-2.8))-1.8,min(box(vec2(abs(x+2.4)-1.6,y+3.),vec2(.45,2.)),box(p+vec2(2.4,1.),vec2(2.,.7)))));
 if(i==7)return min(box(p-vec2(0,1.),vec2(4.,3.4)),abs(length(p+vec2(0,2.))-2.)-.65);
 if(i==10)return min(box(p,vec2(1.4,5.)),box(p,vec2(5.,1.4)));
 return length(p)-2.;
}
flat in float alpha;
void drawSymbol(){

 vec3 pathInk=dark?vec3(.31,.34,.40):routeInk;
 if(kind==41){
 frag=vec4(pathInk,clamp(.5+routePaint.x-abs(uv.y),0.,1.));return;
 }
 if(kind==42||kind==43){
 // Derivatives convert map distances to pixels for subpixel antialiasing.
 vec2 pixel=max(sqrt(dFdx(uv)*dFdx(uv)+dFdy(uv)*dFdy(uv)),vec2(1e-7));
 float x=abs(uv.y)/pixel.y,h=routePaint.x/pixel.y;
 float spacing=routePaint.z/pixel.x;
 if(kind==43){
 // Fade from a footpath to separate bars only when the gaps resolve.
 float detail=smoothstep(2.,4.5,spacing);
 float d=abs(fract(uv.x/routePaint.z)-.5)*spacing;
 float bar=clamp(.5+.5*routePaint.y/pixel.x-d,0.,1.);
 float edge=clamp(.5+h-x,0.,1.);
 vec3 ink=dark?vec3(.74,.80,.86):mix(vec3(.32,.40,.52),vec3(1.),bar);
 float coverage=dark?.59*bar:mix(.23,.88,bar);
 frag=vec4(mix(pathInk,ink,detail),mix(clamp(1.55-x,0.,1.),edge*coverage,detail));return;
 }
 float ties=abs(fract(uv.x/routePaint.z+.5)-.5)*spacing;
 float rail=abs(x-h)-clamp(.5*routePaint.y/pixel.y,.42,1.85);
 float tie=max(ties-clamp(.5*routePaint.y/pixel.x,.45,1.95),x-1.24*h);
 float rails=clamp(.5-rail,0.,1.);
 float sleepers=clamp(.5-tie,0.,1.)*smoothstep(2.6,5.,spacing);
 float line=clamp(1.05-x,0.,1.);
 float coverage=mix(line,max(rails,sleepers),smoothstep(.42,1.35,h));
 // Keep rail corridors quiet, especially where several tracks converge.
 vec3 ink=dark?vec3(.33,.36,.425):routeInk;
 frag=vec4(ink,coverage*mix(.40,.62,smoothstep(.5,2.,h)));return;
 }
 if(kind==40){
 // Dashes stay at fixed route distances. When the gap doubles,
 // reveal the midpoint dash without shifting either neighbour.
 float along=uv.x/invDepth;
 float units=max(length(vec2(dFdx(along),dFdy(along))),1e-6);
 float period=exp2(ceil(log2(units*routePaint.z)));
 float spacing=period/units;
 float centre=abs(fract(along/period+.5)-.5)*spacing;
 float middle=spacing*.5-centre;
 float reveal=smoothstep(1.18,1.90,spacing/routePaint.z);
 float dash=max(clamp(.5+routePaint.y*.5-centre,0.,1.),reveal*clamp(.5+routePaint.y*.5-middle,0.,1.));
 float d=abs(uv.y)-routePaint.x;
 vec3 ink=dark?vec3(.21,.38,.55):routeInk;
 frag=vec4(ink,.88*dash*clamp(.5-d,0.,1.));return;
 }
 if(kind>=20){int i=kind-20;
 float r=length(uv);
 vec3 fill=mix(tint(i),vec3(1.),smoothstep(8.4,9.4,r));
 if(dark){
    vec3 icon=mix(tint(i),vec3(.92,.94,1.),.35);
    fill=mix(icon,vec3(.028,.055,.09),smoothstep(8.,9.4,r));
    frag=vec4(mix(fill,vec3(.025,.053,.085),1.-smoothstep(-.45,.45,symbol(i,uv))),1.-smoothstep(10.,11.,r));return;
 }
 frag=vec4(mix(fill,vec3(1.),1.-smoothstep(-.45,.45,symbol(i,uv))),1.-smoothstep(10.,11.,r));return;}
 vec2 a=texture(fontAtlas,uv).rg;
 a.r=smoothstep(.035,.965,a.r);
 vec3 ink=dark?(kind==0||kind>=9?vec3(.77,.80,.86):mix(tint(kind),vec3(1.),.43)):tint(kind);
 frag=vec4(mix(dark?vec3(.045,.078,.12):vec3(1.),ink,a.r),a.g);
}

void main(){drawSymbol();
 frag.a*=alpha;}
