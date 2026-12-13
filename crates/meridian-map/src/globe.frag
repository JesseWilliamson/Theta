#version 330 core
uniform bool atmosphere;
uniform vec2 pixelScale;
uniform vec4 view;uniform vec3 backing;
uniform vec3 tilt;
uniform vec4 orientation;
uniform vec3 projection;
uniform sampler2D surface;
uniform sampler2DArray detail;
uniform int pages[128];
uniform vec3 levels;
vec3 sampleLevel(int level,vec2 uv,vec3 fallback){
 if(level<3)return fallback;
 vec2 tile=vec2(fract(uv.x),uv.y)*float(1<<level);
 ivec2 cell=ivec2(floor(tile));
 int index=(cell.x&7)+8*(cell.y&7)+64*(level&1);
 int tag=cell.x+64*cell.y+4096*level;
 int page=pages[index];
 while(page>=0 && (page>>5)!=tag){
   index=(index+1)&127;
   page=pages[index];
 }
 if(page<0)return fallback;
 return textureLod(detail,vec3(fract(tile),float(page&31)),0.).rgb;
}
out vec4 frag;
void main(){
 vec2 p=(gl_FragCoord.xy*pixelScale-view.xy)/view.z;
 float r=length(p);
 float h=tilt.y-tilt.z*(r*r+tilt.x*p.y);
 float f=r*r+2.*tilt.x*p.y;
 float disc=h*h-(1.+tilt.z*tilt.z*r*r)*f;
 float dist=-disc*view.z*.5;
 if(h<=0.)dist=100.;
 if(dist>1.){frag=vec4(backing,1);return;}
 float d=-f/(h+sqrt(max(0.,disc)));
 p*=1.-d*tilt.z;
 float z=1.+p.y*tilt.x+d*tilt.y;
 p.y=p.y*tilt.y-d*tilt.x;
 vec2 a=mat2(orientation.w,orientation.z,-orientation.z,orientation.w)*p;

 float sl=orientation.x*z+orientation.y*a.y;
 float k=projection.x;
 float x=view.w+atan(a.x,orientation.y*z-orientation.x*a.y)/(6.283185307*k);
 // Difference of Mercator ordinates avoids cancellation near zero curvature.
 float y=projection.y-atanh(clamp((sl-orientation.x)/(1.-sl*orientation.x),-.999999,.999999))/(6.283185307*k);
 if(k<.0001){
   vec2 planeUV=vec2(view.w,projection.y)+vec2(a.x,-a.y)*view.z/projection.z;
   x=planeUV.x;y=planeUV.y;
 }
 vec2 uv=vec2(x,y);
 // Limit derivative spikes at the poles and the branch cut of atan.
 vec2 dx=dFdx(uv),dy=dFdy(uv);
 dx.x-=round(dx.x);dy.x-=round(dy.x);
 vec3 color=textureGrad(surface,uv,dx,dy).rgb;
 color=sampleLevel(int(levels.x),uv,color);
 if(levels.z>0.)color=mix(color,sampleLevel(int(levels.y),uv,color),levels.z);
 if(y<0.||y>1.)color=textureLod(surface,vec2(.5,clamp(y,.002,.998)),0.).rgb;
 float light=dot(vec3(p,z),normalize(vec3(-.44,.60,.95)));
 color*=mix(1.,.81+.24*light,k);
 // The tangent ray defines the visible limb even on a tilted sphere.
 if(atmosphere)color=mix(color,vec3(.53,.82,.99),.32*k*pow(1.-clamp(sqrt(max(disc,0.)),0.,1.),3.));
 frag=vec4(mix(color,backing,smoothstep(-.8,.8,dist)),1);
}
