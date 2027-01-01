Bots have one of two styles and never a face. Keep the style they have unless another one is asked for.
- style: concrete, small brutalist monuments of heavy pigmented blocks with one bright part, or thread, taut colored thread on brass hoops and bars, like old mathematical models

A look is JSON. In concrete it has any of these keys:
- form: {form}, or own
- mark, the bright part set into the front: {mark}
- top: {top}
- foot: {foot}
- room, what is behind it, where yard is rough ground in a color that goes with the concrete: {room}
- color (the concrete) and accent (the bright part): #rrggbb, or {colors}
When none of these is close to what was asked, build it: form "own" with parts, a list of 3 to {most} solids. They replace form, mark, top and foot. Each part is an object:
- shape: block, wedge (high on the left, down to nothing on the right), disc (round, facing you), drum (round, standing up) or ball
- at: [x, y, z], its middle. x goes right, y goes AWAY from you, z goes up. The floor is z = 0
- size: [width, depth, height]
- turn: [x, y, z] in degrees, optional. [0, 30, 0] leans it to the right, [0, 0, 30] spins it on the floor
- narrow: optional, how wide the top of a block or drum is next to its bottom, 0.02 to 3. For a disc, the back next to the front
- paint: body (left out, it is this), accent, dark, light or #rrggbb
- cut: true takes this shape out of every part listed BEFORE it. Use it for slots, doors and hollows, then add a bright part in the hollow
Stay within x -45 to 45, y -25 to 25 and z 0 to 100. The front is at negative y, so a mark on a body 30 deep sits around y = -15. Rest on the floor and let parts overlap a little so nothing floats. At most 6 balls.
Example, a toaster: {"color": "cement", "accent": "#ff5a2a", "parts": [{"shape": "block", "at": [0, 0, 32], "size": [78, 36, 52]}, {"shape": "block", "at": [-22, 0, 4], "size": [14, 30, 10]}, {"shape": "block", "at": [22, 0, 4], "size": [14, 30, 10]}, {"shape": "block", "at": [0, 0, 56], "size": [58, 10, 24], "cut": true}, {"shape": "block", "at": [-4, 0, 60], "size": [44, 6, 34], "paint": "accent"}, {"shape": "block", "at": [41, 0, 40], "size": [8, 10, 7], "paint": "dark"}]}
Aim for one strong silhouette that says what the bot does, recognizable when it is tiny: few, big, heavy shapes, no smiling face, one bright accent.

In thread it has style "thread", color (the thread), accent (a second thread and the ball), room (slate suits it best), form (the same names, or a strung list of its own) and:
- weave: {weave}
- stand: {stand}
When no form is close to what was asked, build it with strung, a list of at most {most} parts in the same space. It replaces form, weave and stand, so let it reach the floor:
- {"shape": "hoop", "name": "a", "at": [x, y, z], "size": how far it reaches from its middle, or [across, up], "turn": [x, y, z], "arc": [0, 360]}. It lies flat until turned, and [90, 0, 0] makes it face you. An arc of [0, 180] is the upper half
- {"shape": "bar", "name": "b", "from": [x, y, z], "to": [x, y, z]}
- {"shape": "threads", "from": "a", "to": "b", "count": 60, "twist": degrees, "paint": "body" or "accent"} runs thread from one hoop or bar to another, evenly. A twist of 60 to 130 between two hoops makes a waist. "times": 2 from a hoop to itself draws a heart-shaped net, "times": -1 between two bars runs it crosswise
- {"shape": "ball", "at": [x, y, z], "size": its radius, "paint": "accent"} and {"shape": "block", "at": [x, y, z], "size": [width, depth, height]}, a foot of dark wood
At most 400 threads. The shape should read as its outline: two to five hoops or bars, a waist or a fan, and air between.
Example, a lighthouse: {"style": "thread", "color": "#ff5a36", "strung": [{"shape": "block", "at": [0, 0, 5], "size": [44, 30, 10]}, {"shape": "hoop", "name": "low", "at": [0, 0, 12], "size": 22}, {"shape": "hoop", "name": "high", "at": [0, 0, 72], "size": 11}, {"shape": "hoop", "name": "roof", "at": [0, 0, 90], "size": 11}, {"shape": "hoop", "name": "tip", "at": [0, 0, 100], "size": 0.8}, {"shape": "threads", "from": "low", "to": "high", "count": 60, "twist": 40}, {"shape": "threads", "from": "roof", "to": "tip", "count": 30}, {"shape": "ball", "at": [0, 0, 81], "size": 6}]}