"""Ein ESXi-Host ohne Bastion: zum Nachsehen und Aufräumen in den Tests."""
import re, ssl, urllib.request

from hilfen import p

TRUST = ssl._create_unverified_context()


class Esx:
    def __init__(self, host, user, password):
        self.host, self.cookie = host, ""
        self.call("ServiceInstance", "ServiceInstance", "RetrieveServiceContent")
        self.call("SessionManager", "ha-sessionmgr", "Login", f"<userName>{user}</userName><password>{password}</password>")

    def call(self, kind, id, method, args=""):
        body = f'''<Envelope xmlns="http://schemas.xmlsoap.org/soap/envelope/"><Body><{method} xmlns="urn:vim25"><_this type="{kind}">{id}</_this>{args}</{method}></Body></Envelope>'''
        head = {"SOAPAction": "urn:vim25/6.5", "Content-Type": "text/xml", "Cookie": self.cookie}
        req = urllib.request.Request(f"https://{self.host}/sdk", body.encode(), head)
        with urllib.request.urlopen(req, timeout=60, context=TRUST) as r:
            self.cookie = self.cookie or (r.headers.get("Set-Cookie") or "").split(";")[0]
            return r.read().decode()

    def vms(self):
        """Name → Kennung"""
        spec = """<specSet><propSet><type>VirtualMachine</type><pathSet>name</pathSet></propSet><objectSet><obj type="Folder">ha-folder-vm</obj>
            <selectSet xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:type="TraversalSpec"><type>Folder</type><path>childEntity</path></selectSet></objectSet></specSet>"""
        text = self.call("PropertyCollector", "ha-property-collector", "RetrieveProperties", spec)
        return {n: i for i, n in re.findall(r'<obj type="VirtualMachine">(\d+)</obj>.*?<val[^>]*>([^<]*)</val>', text, re.S)}

    def property(self, name, path):
        spec = f'''<specSet><propSet><type>VirtualMachine</type><pathSet>{path}</pathSet></propSet>
            <objectSet><obj type="VirtualMachine">{self.vms()[name]}</obj></objectSet></specSet>'''
        text = self.call("PropertyCollector", "ha-property-collector", "RetrieveProperties", spec)
        return (re.findall(r"<val[^>]*>(.*)</val>", text, re.S) or [""])[0]

    def destroy(self, name):
        if self.property(name, "runtime.powerState") != "poweredOff":
            self.call("VirtualMachine", self.vms()[name], "PowerOffVM_Task")
            p.until(f"{name} aus", lambda: self.property(name, "runtime.powerState") == "poweredOff", 60)
        self.call("VirtualMachine", self.vms()[name], "Destroy_Task")
        p.until(f"{name} gelöscht", lambda: name not in self.vms(), 60)
