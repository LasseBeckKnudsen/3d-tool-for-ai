import json,sys,numpy as np
from PIL import Image, ImageDraw
PAL={'torso':(200,60,60),'head':(230,200,60),'neck':(255,140,0)}
def colfor(p,c,mode):
    if mode=='col': return tuple(int(255*min(1,x)**(1/2.2)) for x in c)
    base=p.split('_')[0]; side=p.endswith('_r')
    tab={'upperarm':(60,120,230),'lowerarm':(60,200,230),'hand':(150,60,230),'upperleg':(60,180,60),'lowerleg':(150,220,90),'foot':(90,90,90),'arm':(60,120,230),'leg':(60,180,60)}
    c=PAL.get(p) or tab.get(base,(0,0,0))
    return tuple(int(v*0.6) for v in c) if side else c
def draw(files,out,mode='part',S=260):
    ims=[]
    for f in files:
        d=json.load(open(f));P=np.array(d['positions']);parts=d['parts'];C=d['colors']
        h=P[:,2].max()-P[:,2].min(); s=(S-20)/max(h,np.ptp(P[:,0]),1e-6)
        im=Image.new('RGB',(2*S,S+16),'white');dr=ImageDraw.Draw(im)
        for view,ox in ((0,0),(1,S)):
            ax=0 if view==0 else 1
            order=np.argsort(P[:,1] if view==0 else -P[:,0])[::-1]
            for i in order:
                x=ox+S/2+(P[i,ax]-(P[:,ax].max()+P[:,ax].min())/2)*s; y=S-10-(P[i,2]-P[:,2].min())*s
                dr.point((x,y),fill=colfor(parts[i],C[i],mode))
        jn=d.get('joints',{})
        dr.text((4,S),f.split('/')[-1],fill=(0,0,0))
        ims.append(im)
    W=2*S;cols=3;M=Image.new('RGB',(W*cols,(S+16)*((len(ims)+cols-1)//cols)),'white')
    for i,im in enumerate(ims): M.paste(im,((i%cols)*W,(i//cols)*(S+16)))
    M.save(out)
if __name__=='__main__': draw(sys.argv[3:],sys.argv[1],sys.argv[2])
