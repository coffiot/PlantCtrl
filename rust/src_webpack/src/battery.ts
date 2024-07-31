interface FirmeWareFlashRequest{
    name: string
  }

let flash5ah12vlifepo = document.getElementById("flash5ah12vlifepo") as HTMLButtonElement;

let flash_message = document.getElementById("flash_message") as HTMLElement;



export async function streamToText(stream: ReadableStream<Uint8Array>): Promise<string> {
  let result = '';
  const reader = stream.pipeThrough(new TextDecoderStream()).getReader();
  while (true) {
      const { done, value } = await reader.read();
      if (done) {
          break;
      }
      result += value;
      flash_message.innerHTML = result;
      flash_message.scrollTop = flash_message.scrollHeight;

  }
  return result;
}

flash5ah12vlifepo.onclick = async function (){
    var body:FirmeWareFlashRequest = {
      name: "flash5ah12vlifepo"
    } 

    var pretty = JSON.stringify(body, undefined, 1);
    fetch("/flashbattery", {
      method :"POST",
      body: pretty
    }).then((response) => response.body)
    .then((body) => {
      streamToText(body)
    });
};