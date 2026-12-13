---
layout: site-doc
title: "Learning to see the structure"
description: "Building the Browser, looking at module dependencies, and teaching agents to look again."
article_class: journey
blog_order: 4
---

[Blog](blog.html) / The Unfolding of Remuda · Part 4 of 5
{:.journey-byline}

# Learning to see the structure

Jeongsoo Park · [Original in Korean](https://wiki.wooridle.net/TheUnfoldingOfRemuda)
{:.journey-byline}

- [15. Other People Had Been Thinking Along the Same Lines](#chapter-15)
- [16. Do I Need a Terminal on My Phone?](#chapter-16)
- [17. What the Build Times Were Telling Me](#chapter-17)
- [18. Helping AI See a Good Structure](#chapter-18)

## 15. Other People Had Been Thinking Along the Same Lines
{: #chapter-15}

*Convergent design, different contexts*

When I started cc-butler, I paid little attention to what similar software was out there.

I’d seen cmux, liked its session list, and wanted to put one in Emacs. That was how it started.

Then I began to hear about more tools. I learned about agent managers such as Orca and found out that other people were building their own ways to run coding agents.

### How did we end up with such similar ideas?

Around the time I was making Remuda’s cluster, I came across a tool called Herdr. It also had a way of running agents across computers.

I was surprised when I looked closer. Its makers seemed to have wrestled with many of the same questions. They’d used Rust. They’d embedded a runtime, and the runtime they’d chosen was Lua. Even their concerns about handling PTY output looked familiar to me.

I’d started a standalone program because Emacs was crashing. I’d chosen Rust with installation and distribution in mind. I’d embedded a runtime because I wanted something I could extend as I had with Emacs. I’d considered Guile and other languages and ended up with Lua. When one computer ran out of resources, I’d connected several in a cluster.

Somewhere else, a piece of software with a similar shape was taking form. That amazed me.

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-21-sept29.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-21-sept29.png" alt="September 29, 2026, GoP. The day I found Herdr." loading="lazy"></a>
  <figcaption>September 29, 2026, GoP. The day I found Herdr.</figcaption>
</figure>

### Had I wasted my time?

I also thought, have I gone to all this trouble for nothing? If other people were already making something similar, did I really have to spend this much time making mine?

I heard about teams that had raised money to make software like this. So there was a market for it. I’d been making something I needed. Other people saw a business.

I wondered what would have happened if I’d finished it and made it public a little sooner. With two or three months’ head start, I might have been the first to plant a flag.

I felt a little regret about that.

At the time, though, I cared more about making a tool for the work in front of me than making a product for other people. I wanted to talk to Butler on Matrix, put my computers to work together, and keep the live programming environment I’d enjoyed in Emacs. A matching feature list would only get me so far. I wanted to see whether I could work the way I wanted to in it.

### I didn’t find myself reaching for it

For a while I didn’t try Herdr. I think my pride was a little hurt.

A month or two after discovering it, I gave it a try. It addressed a similar problem and made similar technical choices. Once I’d used it, I found myself reaching for it less than I’d expected.

As I looked at how to set up the cluster, SSH felt like a hurdle. Some of my computers ran an SSH daemon and others didn’t. Having to set that up first was awkward in my environment. For someone else, SSH might be familiar and convenient. It can be a good choice if the infrastructure is already set up that way.

### Form and context

That brings to mind the fit between form and context in Christopher Alexander’s early book *Notes on the Synthesis of Form*.

A form has to work in the context where you put it.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/15-1.svg' | relative_url }}"><img src="{{ '/assets/journey/15-1.svg' | relative_url }}" width="1052" height="468" alt="The same cluster feature in two different settings" loading="lazy"></a>
  <figcaption>The same cluster feature in two different settings</figcaption>
</figure>

Two tools can both list cluster support. Setting up a cluster and using it can feel quite different in each.

The prerequisites, the preparation you need to do, and the environment you already work in all affect the experience. The tool I’d made fit my environment better. Someone working in a different environment might reach for a different tool.

I came away feeling there was something to my decision to make what I needed.

We’d set out from different places. Even working on similar problems, we could build things that took different forms.

Remuda’s features had started with things I wanted to do. I needed a session list. I wanted a document at the side. I wanted to see whether an agent could do the typing I was doing. There were still things I wanted to try in the environment I’d made.

And there were still things I wanted to build.

## 16. Do I Need a Terminal on My Phone?
{: #chapter-16}

*Choosing the right modality*

Running agents through Matrix and Element was useful for a while.

As I used them, I found some things awkward. I wanted to visit the child sessions as well as talking to Butler. I wanted to go and find the file I needed, without waiting until someone sent it to me.

I particularly wanted to use it on the iPad, where some things in Element didn’t work properly.

I also had a hard time viewing HTML documents the way I wanted.

For a while I thought about building another Matrix client like Element.

### Did I really need a messenger?

When I thought through what I wanted to do, improving the messenger would only take me part of the way.

I wanted to visit a session myself. I wanted to see its terminal if I needed to. I wanted to find what the agents had made and open HTML documents and images on the spot.

One day I thought, why don’t I just make a GUI?

Remuda had a session list, a cluster, and Drive. I could give them a place on the same screen. Pick a session from the list and see its terminal. Pick a file in Drive and see its contents in the document panel.

That was the Remuda Browser.

In Emacs I’d worked with sessions on the left, the active session in the middle, and a document on the right. This time I could see further. I could open documents made by sessions on several computers.

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-nov26-browser.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-nov26-browser.png" alt="November 26, 2026, GoP. A skill document opened from the virtual drive in Remuda Browser." loading="lazy"></a>
  <figcaption>November 26, 2026, GoP. A skill document opened from the virtual drive in Remuda Browser.</figcaption>
</figure>

### I was tired of terminals

The GUI changed how I worked with agents.

In Matrix I’d mostly talked to the Butlers. In the GUI I could visit the sessions myself.

Then I noticed something else.

Did I need to look at a terminal every time I wanted to talk to an agent? To be honest, I was tired of looking at terminals all day. On Facebook I saw a post about someone making a tool to make terminal input easier on a phone.

I had a different question. Was a terminal the right way to talk to an agent on a phone in the first place?

### What I wanted to do was talk

These were the things I wanted to say.

Could you work on this? How far did you get? What went wrong? Is there another way? Can you show me what you made?

Did I need to see all the terminal output to have that conversation?

Sometimes I wanted to know what command the agent ran, what file it read, or what tool it called. I could look in the terminal.

Most of the time I wanted to talk at a higher level. The agent could take care of the steps and tell me what I needed to know.

I once compared it to a machine room. Terminal mode is like walking into the room and working the equipment yourself. I want to be able to go in whenever I need to. I also want somewhere I can give people work and talk to them without standing in the machine room all day.

### There it was again

When I heard about Orca 2.0 and the Orca bot I thought, maybe the game’s nearly over.

Then I thought, well, I have a chat mode.

Then I found that Orca had a chat mode too. Oh, they have that as well.

I wondered if the design behind their chat was different from what I had in mind. From the outside it looked as though they might be rendering terminal input and output in a different form. I hadn’t used it enough or studied the code, so I couldn’t say how it actually worked.

I had something else in mind for Remuda.

### A different act

In Remuda, doing work in the terminal and sending me a message were two separate acts for the agent.

The agent used a tool call to write and send a message. It could tell me what it had done, what it had found, and where it needed a decision. Sending that message was another action the agent took in addition to the work it had done in the terminal.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/16-1.svg' | relative_url }}"><img src="{{ '/assets/journey/16-1.svg' | relative_url }}" width="958" height="520" alt="Terminal-centered communication and a separate messaging channel" loading="lazy"></a>
  <figcaption>Terminal-centered communication and a separate messaging channel</figcaption>
</figure>

In early December I quickly put together a phone app and started using it. Instead of following every line of a terminal on a small screen, I talked through the messages that came in via MCP. We tried out different ways to list the conversation threads and reply inside one.

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-dec03-mobile.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-dec03-mobile.png" alt="December 3, 2026, GoP. An exchange carried over MCP in the mobile app." loading="lazy"></a>
  <figcaption>December 3, 2026, GoP. An exchange carried over MCP in the mobile app.</figcaption>
</figure>

I still thought there was something worth exploring in the direction I was going.

Making a terminal comfortable to operate on a phone and making it comfortable to work with agents on a phone were different problems.

And Remuda already had the pieces I needed for the second one.

## 17. What the Build Times Were Telling Me
{: #chapter-17}

*Seeing the architecture*

While I was building Remuda Browser, I ran into another problem. Builds took too long.

With several agents working, changes and builds happened in different places at the same time. Compiling Rust uses a lot of CPU and memory. The computers were already busy with agents. I could make features faster, and the load from building them was becoming a bottleneck of its own.

At first I needed to build a terminal multiplexer, embed Lua, and run Butler on top. Now I had the Browser and I was adding features there. The daemon and the Browser were doing quite different jobs. The way I developed them gave them too little separation.

### Did these things need to build together?

I wanted to separate the pieces that belonged together from the ones that didn’t.

Changing the Browser had become a different kind of task from changing the daemon. Why rebuild the daemon because I’d changed the way the Browser displayed something? I wanted to pull apart the things that could change independently.

It mattered that I was using Remuda to develop Remuda. The daemon was the environment the agents I was working with were actually running in. When I changed how the Browser displayed something, I wanted to be able to leave that environment alone.

Problems I’d already fixed also came back. Something that had worked would stop working. An agent could fix it when I asked, then changing something else might bring the problem back. I began to think that fixing each feature as it broke would only get me so far.

I wanted to look at the architecture as it stood. How do you do that? There were already hundreds of files. I could read them one by one and still have a hard time seeing the whole thing.

### Something I knew from social network analysis

I thought of some techniques I’d used in social network analysis.

When you study relationships between people, you can look at who is connected to whom, who forms a group, and who connects one group to another.

Could I look at the dependencies between software modules as a network? In fact, I’d analyzed code this way at a previous company.

I asked the agents to investigate the dependencies between modules. They drew dependency graphs and block diagrams. We looked at a dendrogram to see which modules clustered together.

I was looking for cohesive groups with plenty of links inside and relatively few links outside. There could still be links between groups. I wanted to be able to see the job of each group and its relationship to the others.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/17-1.svg' | relative_url }}"><img src="{{ '/assets/journey/17-1.svg' | relative_url }}" width="1000" height="546" alt="A dependency network and a dendrogram" loading="lazy"></a>
  <figcaption>A dependency network and a dendrogram</figcaption>
</figure>

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-dec02-architecture.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-dec02-architecture.png" alt="December 2, 2026. In the original image, the upper left graph shows the dependencies after the changes and the upper right shows them before." loading="lazy"></a>
  <figcaption>December 2, 2026. In the original image, the upper left graph shows the dependencies after the changes and the upper right shows them before.</figcaption>
</figure>

I’d brought a method I used in one field into the work of understanding a software system.

### Looking at the actual structure

You can get the dependencies as data. You can put which files refer to which other files into a CSV.

I wanted to see their shape. Where did the dependencies concentrate? Did related modules form groups? Were modules with different responsibilities tangled up without a good reason?

I had the AI draw a picture and look at it too.

Look here. Isn’t this leaning too far to one side? Where are the groups that ought to hold together? Would the structure feel more natural if we pulled something apart?

### What happened when I worked only from the bottom up

I began by analyzing the real dependencies and asking the agents to refactor based on the analysis. We worked from the bottom up, grouping nearby pieces and reducing links we didn’t need.

It didn’t work as well as I’d expected. Studying the current structure could only get me so far beyond it. We fixed one local problem after another and seemed to keep going around the same place. It was hard to get out of local optimization.

The files with many connections might have been closely related. They might also have had many connections because of the way we’d implemented them. If I wanted those relationships to change, grouping what was already linked wasn’t enough.

So I had the agents draw the architecture from the top down too. We thought about Remuda as a whole, what the different pieces should do, and which could change on their own. Then we brought the structure we found from the bottom up together with the one we’d imagined from the top down.

That was when something else I’d done before came back to me.

It was something I’d used in coaching.

## 18. Helping AI See a Good Structure
{: #chapter-18}

*Coaching, vision, and self-feedback*

When I was refactoring Remuda, I think I drew quite a bit on what I’d done in coaching.

One of those things was bringing the As-Is and the To-Be together.

### Getting stuck in the present

It’s important to understand the As-Is. How is the code organized now? Which modules depend on each other? What problems actually show up?

Looking only at the As-Is, you can get trapped in what is already there. You improve one thing, then another. From far enough away, you may still be going around in circles.

Looking only at the To-Be can take you away from reality. You draw a plausible architecture without taking the constraints and relationships in the actual code into account.

I had the agents look at both. Find the structure that’s there. Envision a better one. Bring them together.

Either could come first. I wanted each perspective to change the other.

The first target architecture I had them draw had pieces called Operator Workspace, Butler, Cluster Contracts, and Execution Node. We were distinguishing the user’s workspace, the organization of agents, the relationships between computers, and the place where a session actually ran.

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-dec02-architecture.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-dec02-architecture.png" alt="December 2, 2026. The first target architecture is at the bottom of the original image." loading="lazy"></a>
  <figcaption>December 2, 2026. The first target architecture is at the bottom of the original image.</figcaption>
</figure>

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/18-1.svg' | relative_url }}"><img src="{{ '/assets/journey/18-1.svg' | relative_url }}" width="680" height="368" alt="Bringing As-Is analysis and To-Be design together" loading="lazy"></a>
  <figcaption>Bringing As-Is analysis and To-Be design together</figcaption>
</figure>

### Seeing the data and seeing the structure

I had the AI look at the As-Is visually. There were hundreds of files and dependencies between them. It could read them in a CSV. I asked it to draw the dependencies and then look at its picture using vision.

Look here. Doesn’t it lean too far to one side? Aren’t there things that should form a group but don’t?

Those were the things I said.

We looked at the To-Be after drawing it too. Look at this. Isn’t this architecture a little more beautiful?

### A good structure might be beautiful

One of the ideas that inspired me in Christopher Alexander’s books was how he thought of ornament and function together. Beauty belonged to how the thing worked. It could be more than something added at the end.

A good structure can have a geometric beauty.

Could I look at software that way too? Related things gather naturally. Each part holds together. The parts relate to each other in ways that make sense. Would that structure show a kind of order when I looked at it?

A pretty diagram can still depict a poor architecture. Choose a different layout for the same dependency graph and it may look very different. The picture could only take us so far.

I still found it worthwhile to look at the shape as a whole, spot a possible problem, and check it against the code and the dependencies.

### Looking again

I had them repeat that process.

Investigate the dependencies in the current code. Draw them. Use vision to look at the drawing. Find a weakness and change the code. Investigate the dependencies again. Draw them again and look again. Is it better than before? Where does it still fall short? Make another change.

I wanted a self-feedback loop. I wanted the agents to be able to look at and evaluate the result of a change, then use what they saw to improve it.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/18-2.svg' | relative_url }}"><img src="{{ '/assets/journey/18-2.svg' | relative_url }}" width="500" height="436" alt="The feedback loop for observing and improving structure" loading="lazy"></a>
  <figcaption>The feedback loop for observing and improving structure</figcaption>
</figure>

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-diagram-18.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-diagram-18.png" alt="The original diagram shows the feedback loop from observing dependencies to revising the code and observing again." loading="lazy"></a>
  <figcaption>The original diagram shows the feedback loop from observing dependencies to revising the code and observing again.</figcaption>
</figure>

After a few cycles I wanted to draw the To-Be again. Once the structure showed more clearly, I asked the agents to think through its major pieces once more. Entry-point Composition, Remuda Extension Runtime, Operations and Delivery, Cluster and Connections, and Shared Policy emerged.

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-dec02-target.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-dec02-target.png" alt="The target architecture, drawn again later the same day." loading="lazy"></a>
  <figcaption>The target architecture, drawn again later the same day.</figcaption>
</figure>

As the code got better, I could see elements I hadn’t seen clearly before and reconsider what I wanted the structure to become. In Alexander’s language, the latent centers became easier to see. The agents had another chance to look at what they’d made. I was looking at it too, finding things I hadn’t thought of at first.

### What does it take to recognize a good result?

Using AI has made me think about judgment.

Being able to make something and knowing whether it’s good are different abilities. An AI can write a lot of code and still produce a poor structure. I think it matters as much to give it a way to look at and evaluate what it makes as it does to tell it what to make.

A test can tell you whether an explicit condition holds. Judging the structure as a whole may take other kinds of observation and feedback. Getting an agent to look at its dependency graph with vision was one attempt.

Techniques I’d used in coaching people, methods I’d used in social network analysis, and things I’d thought about while reading Alexander all met in the work of building software with AI.

That was quite an experience too.

- [Previous · Across boundaries](journey-across-boundaries.html)
- [Next · The unfolding](journey-the-unfolding.html)
