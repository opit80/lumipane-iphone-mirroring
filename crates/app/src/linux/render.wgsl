// Phone space and lighting match Windows ps_body; output is premultiplied.
struct Body {
    to_mm: array<vec4f, 2>, body: vec4f, screen: vec4f,
    style: vec4f, tint: vec4f, light: vec4f, keys: array<vec4f, 6>,
}
struct Params {
    window: vec4f, view: vec4f, flags: vec4f,
    range: vec4f, matrix: vec4f, chroma: vec4f, bounds: vec4f,
    phone: Body, dots: array<vec4f, 2>, colors: array<vec4f, 2>,
}
@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var tex_y: texture_2d<f32>;
@group(0) @binding(2) var tex_uv: texture_2d<f32>;
@group(0) @binding(3) var overlay: texture_2d<f32>;
@group(0) @binding(4) var smp: sampler;
const GLASS = vec3f(0.012, 0.012, 0.014);
fn sat(x: f32) -> f32 { return clamp(x, 0.0, 1.0); }
fn sd_rrect(q: vec2f, r: vec4f, rad: f32) -> f32 {
    let h = r.zw * 0.5;
    let d = abs(q - r.xy - h) - (h - rad);
    return length(max(d, vec2f(0))) + min(max(d.x, d.y), 0.0) - rad;
}
fn normal(q: vec2f, r: vec4f, rad: f32) -> vec2f {
    let c = r.xy + r.zw * 0.5;
    let d = abs(q - c) - (r.zw * 0.5 - rad);
    var n = select(vec2f(0,1), vec2f(1,0), d.x > d.y);
    if d.x > 0.0 && d.y > 0.0 { n = normalize(d); }
    return n * select(vec2f(-1), vec2f(1), q - c >= vec2f(0));
}
fn metal(base: vec3f, n: vec3f, surface: f32) -> vec3f {
    let l = normalize(vec3f(p.phone.light.xy * 0.8, 0.6));
    let h = normalize(l + vec3f(0,0,1));
    let diff = sat(dot(n,l)); let nh = sat(dot(n,h));
    if surface > 1.5 { return base * (0.45 + 0.5 * diff) + 0.28 * pow(nh,16.0) * mix(vec3f(1),base,0.4); }
    if surface > 0.5 {
        let r = reflect(vec3f(0,0,-1),n);
        let env = 0.3 + 0.7 * smoothstep(-0.2,0.8,dot(r.xy,p.phone.light.xy));
        return base * (0.15 + 0.75 * env) + 0.08 * env + 0.7 * pow(nh,70.0);
    }
    return base * (0.5 + 0.45 * diff) + 0.22 * pow(nh,10.0) * mix(vec3f(1),base,0.5);
}
fn hash(x: f32) -> f32 { return fract(sin(x * 12.9898) * 43758.5453); }
fn home_face(q: vec2f, initial: vec3f, px: f32) -> vec3f {
    let b = p.phone;
    let cx = b.body.x * 0.5;
    let hc = vec2f(cx, (b.screen.y + b.screen.w + b.body.y) * 0.5);
    let dh = length(q-hc) - 5.5;
    let hn = normalize(q-hc+vec2f(1e-5));
    let ring = metal(vec3f(0.16,0.16,0.17), vec3f(hn*0.6,0.8),1.0);
    let cup = GLASS + 0.035 * sat(0.5 - 0.5 * dot(hn,b.light.xy)) * sat(1.0 + dh/3.0);
    var face = mix(initial,ring,sat(0.5-dh/px));
    face = mix(face,cup,sat(0.5-(dh+0.35)/px));
    let ey = b.screen.y * 0.5;
    let de = sd_rrect(q,vec4f(cx-5.0,ey-0.55,10.0,1.1),0.55);
    face = mix(face,vec3f(0.05,0.05,0.055),sat(0.5-de/px));
    let cam = vec2f(cx-8.5,ey);
    face = mix(face,vec3f(0.035,0.035,0.045),sat(0.5-(length(q-cam)-1.2)/px));
    let glint = length(q-cam-b.light.xy*0.45)-0.28;
    return mix(face,vec3f(0.3,0.3,0.34),0.6*sat(0.5-glint/px));
}
fn phone(pos: vec2f) -> vec4f {
    let b = p.phone;
    let q = vec2f(dot(b.to_mm[0].xy,pos)+b.to_mm[0].z, dot(b.to_mm[1].xy,pos)+b.to_mm[1].z);
    let px = b.to_mm[0].w;
    if sd_rrect(q,b.screen,b.style.x) < -2.0*px { return vec4f(GLASS,1); }
    let bounds = vec4f(0,0,b.body.xy); let rad = b.body.z;
    let d = sd_rrect(q,bounds,rad);
    let drop = sd_rrect(q-b.light.zw*0.35,bounds,rad);
    let shade = 0.55*(1.0-smoothstep(-0.5,1.1,drop)) + 0.25*(1.0-smoothstep(0.0,0.3,d));
    var col = vec3f(0); var alpha = sat(shade);
    if d > -1.0 && (q.x < 0.5 || q.x > b.body.x-0.5) {
        for (var k=0u; k<6u; k++) {
            let key=b.keys[k]; if key.x == 0.0 { continue; }
            let right=key.x>0.0;
            let r=vec4f(select(-key.w,b.body.x-1.0,right),key.y,key.w+1.0,key.z);
            let kr=min(key.w*0.9,key.z*0.5); let dk=sd_rrect(q,r,kr); let cover=sat(0.5-dk/px);
            if cover<=0.0 { continue; }
            let tilt=mix(1.5,0.35,sat(-dk/key.w)); let n=vec3f(normal(q,r,kr)*sin(tilt),cos(tilt));
            var kc=metal(b.tint.rgb*0.94,n,b.style.y);
            if abs(key.x)>1.5 { kc=metal(vec3f(0.10,0.10,0.11),n,1.0); }
            let rise=select(-q.x,q.x-b.body.x,right);
            kc *= mix(0.55,1.0,sat(rise/max(key.w*0.4,px)));
            col=mix(col,kc,cover); alpha=cover+alpha*(1.0-cover);
        }
    }
    let cover=sat(0.5-d/px);
    if cover>0.0 {
        let band=b.body.w; let n2=normal(q,bounds,rad); var face:vec3f;
        if -d<band {
            let t=sat(-d/band);
            let tilt=select(mix(1.5,0.3,t),mix(1.4,0.06,sat(t/0.4)),b.style.z>0.5);
            face=metal(b.tint.rgb,vec3f(n2*sin(tilt),cos(tilt)),b.style.y);
            if b.style.y>1.5 { face *= 1.0+0.06*(hash(floor(-d/px*1.5))-0.5); }
        } else {
            let inner=-d-band;
            let edge=(1.0-smoothstep(0.0,0.45,inner))*sat(dot(n2,b.light.xy));
            let sheen=0.014*sat(dot(q/b.body.xy-0.5,b.light.xy)*1.4+0.35);
            face=GLASS+0.09*edge*edge+sheen;
            if b.style.w>0.0 { face=home_face(q,face,px); }
        }
        face *= mix(1.0,0.3,sat(1.0-abs(-d-band)/max(px,0.08)));
        col=mix(col,face,cover); alpha=cover+alpha*(1.0-cover);
    }
    // UNORM metal highlights must remain valid premultiplied RGBA, including
    // the cached CPU rim's matching blend at fractional body/key coverage.
    return vec4f(min(col,vec3f(alpha)),alpha);
}
fn active_uv(uv:vec2f,size:vec2f)->vec2f {
    let half=0.5/size; return clamp(uv,half,max(half,p.bounds.xy-half));
}
fn axis_taps(center:f32,span:f32,budget:i32)->i32 {
    if span<=1.0 { return 1; }
    let lo=center-span*0.5; let hi=center+span*0.5;
    return min(budget,i32(ceil((ceil(hi)-floor(lo))*0.5)));
}
fn axis_sample(center:f32,span:f32,tap:i32,budget:i32)->vec2f {
    if span<=1.0 { return vec2f(center,1); }
    let lo=center-span*0.5; let hi=center+span*0.5; let first=floor(lo); let cells=ceil(hi)-first;
    if cells>f32(2*budget) { let step=span/f32(budget); return vec2f(lo+(f32(tap)+0.5)*step,1.0/f32(budget)); }
    let k=first+f32(2*tap);
    let a=max(0.0,min(hi,k+1.0)-max(lo,k)); let b=max(0.0,min(hi,k+2.0)-max(lo,k+1.0)); let weight=a+b;
    return vec2f(k+0.5+b/max(weight,1e-8),weight/span);
}
fn area_y(uv:vec2f,span:vec2f)->f32 {
    let size=vec2f(textureDimensions(tex_y)); let center=uv*size; var out=0.0;
    let nx=axis_taps(center.x,span.x,4); let ny=axis_taps(center.y,span.y,4);
    for(var j=0;j<ny;j++) { let y=axis_sample(center.y,span.y,j,4);
        for(var i=0;i<nx;i++) { let x=axis_sample(center.x,span.x,i,4);
            out += textureSampleLevel(tex_y,smp,active_uv(vec2f(x.x,y.x)/size,size),0).r*x.y*y.y;
        }
    }
    return out;
}
fn area_uv(uv:vec2f,span:vec2f)->vec2f {
    let size=vec2f(textureDimensions(tex_uv)); let center=uv*size; var out=vec2f(0);
    let nx=axis_taps(center.x,span.x,3); let ny=axis_taps(center.y,span.y,3);
    for(var j=0;j<ny;j++) { let y=axis_sample(center.y,span.y,j,3);
        for(var i=0;i<nx;i++) { let x=axis_sample(center.x,span.x,i,3);
            out += textureSampleLevel(tex_uv,smp,active_uv(vec2f(x.x,y.x)/size,size),0).rg*x.y*y.y;
        }
    }
    return out;
}
fn btlinear(v:f32)->f32 { return select(v/4.5,pow(max((v+0.099)/1.099,0.0),1.0/0.45),v>=0.081); }
fn btencoded(v:f32)->f32 { return select(4.5*v,1.099*pow(max(v,0.0),0.45)-0.099,v>=0.018); }
fn video(uv:vec2f,dx:vec2f,dy:vec2f)->vec3f {
    let span=(abs(dx)+abs(dy))*vec2f(textureDimensions(tex_y));
    let ys=vec2f(textureDimensions(tex_y)); let cuv=uv+p.chroma.xy/ys;
    let cs=vec2f(textureDimensions(tex_uv));
    var y=area_y(uv,span); var c=area_uv(cuv,(abs(dx)+abs(dy))*cs);
    if p.bounds.z>0.5 {
        if max(length(dx*ys),length(dy*ys))<=1.0 {
            y=textureSampleLevel(tex_y,smp,active_uv(uv,ys),0).r;
            c=textureSampleLevel(tex_uv,smp,active_uv(cuv,cs),0).rg;
        } else {
            let a=0.25*(dx+dy); let b=0.25*(dx-dy); let offsets=array<vec2f,4>(a,-a,b,-b);
            y=0.0; c=vec2f(0);
            for(var i=0u;i<4u;i++) {
                y+=0.25*textureSampleLevel(tex_y,smp,active_uv(uv+offsets[i],ys),0).r;
                c+=0.25*textureSampleLevel(tex_uv,smp,active_uv(cuv+offsets[i],cs),0).rg;
            }
        }
    }
    y=(y-p.range.y)*p.range.x; c=(c-p.range.w)*p.range.z;
    var rgb=vec3f(y+p.matrix.x*c.y,y+p.matrix.z*c.x+p.matrix.w*c.y,y+p.matrix.y*c.x);
    if p.chroma.z>0.5 {
        rgb.r=y+c.y*select(0.9936,1.7184,c.y<=0.0); rgb.b=y+c.x*select(1.5816,1.9404,c.x<=0.0);
        rgb.g=btencoded((btlinear(y)-0.2627*btlinear(rgb.r)-0.0593*btlinear(rgb.b))/0.6780);
    }
    return clamp(rgb,vec3f(0),vec3f(1));
}
@vertex fn vs_main(@builtin(vertex_index) id:u32)->@builtin(position) vec4f {
    let x=f32((id<<1u)&2u); let y=f32(id&2u);
    return vec4f(x*2.0-1.0,1.0-y*2.0,0,1);
}
@fragment fn fs_main(@builtin(position) pos:vec4f)->@location(0) vec4f {
    var col=vec4f(0);
    if p.flags.y>0.5 { col=phone(pos.xy); }
    let uv0=(pos.xy-p.view.xy)/p.view.zw;
    var uv=uv0;
    if p.window.z==90.0 { uv=vec2f(uv0.y,1.0-uv0.x); }
    if p.window.z==180.0 { uv=1.0-uv0; }
    if p.window.z==270.0 { uv=vec2f(1.0-uv0.y,uv0.x); }
    let dx=dpdx(uv*p.bounds.xy); let dy=dpdy(uv*p.bounds.xy);
    let cover=sat(0.5-sd_rrect(pos.xy,p.view,p.flags.x));
    if all(uv0>=vec2f(0)) && all(uv0<=vec2f(1)) {
        var rgb=GLASS;
        if p.window.w>0.5 { rgb=video(uv*p.bounds.xy,dx,dy); }
        col=vec4f(rgb*cover+col.rgb*(1.0-cover),cover+col.a*(1.0-cover));
    }
    for(var i=0u;i<2u;i++) {
        let dot=p.dots[i]; if dot.z<=0.0 { continue; }
        let d=length(pos.xy-dot.xy)/dot.z;
        let ring=all(p.colors[i].rgb>vec3f(0.99));
        let fill=select(0.35,1.0,!ring || d>0.72);
        let a=p.colors[i].a*sat((1.0-d)*6.0)*fill;
        col=vec4f(p.colors[i].rgb*a+col.rgb*(1.0-a),a+col.a*(1.0-a));
    }
    let ui=textureLoad(overlay,vec2i(pos.xy),0);
    col=ui+col*(1.0-ui.a);
    if p.flags.z>0.5 && col.a>0.0001 { col=vec4f(col.rgb/col.a,col.a); }
    return col;
}
