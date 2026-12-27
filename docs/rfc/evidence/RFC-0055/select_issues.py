import json,re,sys
d=json.load(open(sys.argv[1]))
d=[x for x in d if x['title'].startswith('fix(')]
SC={'terminal','shell','persist','clipboard','sched','remote','input','caps','images','recover','quit','files','tty','pty'}
KW=re.compile(r'\b(tty|pty|termios|SIGWINCH|SIGHUP|SIGTERM|SIGCHLD|SIGTSTP|SIGCONT|signal|child|spawn|reap|zombie|clipboard|OSC ?52|fsync|atomic|rename|xattr|symlink|waker|self-pipe|forkpty|kitty|tmux|xterm|VTE|Apple Terminal|escape sequence|CSI|modifyOtherKeys|bracketed|raw mode|alternate screen|crossterm|macOS|Linux|EAGAIN|EINTR|fd\b|pipe|stdin|stdout|suspend|transport|ssh)\b',re.I)
out=[]
for x in d:
    m=re.match(r'fix\(([^)]*)\)',x['title']); scopes=set(s.strip() for s in m.group(1).split(',')) if m else set()
    hit_scope=bool(scopes&SC)
    hit_title=bool(KW.search(x['title']))
    if hit_scope or hit_title:
        out.append(dict(number=x['number'],title=x['title'],scope=sorted(scopes),why='scope' if hit_scope else 'title',body=(x['body'] or '')[:1500]))
json.dump(out,open(sys.argv[2],'w'),indent=1)
print(len(out))
for o in sorted(out,key=lambda o:o['number']): print(o['number'],o['why'],o['title'][:150])
